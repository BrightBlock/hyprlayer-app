use std::fmt::{Debug, Write as _};
use std::hash::{Hash, Hasher};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use klaw::{Disabled, Fair, Fairness, Machine, Property, Step, Trace, Violation};

pub type Holds<M> = fn(&M, &<M as Model>::Consts) -> bool;

pub type Condition<M> = Box<dyn Fn(&M, &<M as Model>::Consts) -> bool + Send + Sync>;

pub struct Rule<M: Model> {
    pub name: &'static str,
    pub means: &'static str,
    pub holds: Holds<M>,
}

pub struct LeadsTo<M: Model> {
    pub name: &'static str,
    pub means: &'static str,
    pub from: Condition<M>,
    pub to: Condition<M>,
}

pub trait Model: Clone + Debug + Eq + Hash + Send + Sync + 'static {
    type Consts: Debug + Send + Sync + 'static;
    type Action: Clone + Debug + Send + Sync + 'static;

    const RULES: &'static [Rule<Self>];
    const MUST_NOT_DEADLOCK: bool = false;
    const DROPS_DEAD_VALUES: bool = false;
    const HAS_LEADS_TO: bool = false;

    fn init(consts: &Self::Consts) -> Vec<Self>;
    fn actions(&self, consts: &Self::Consts, out: &mut Vec<Self::Action>);
    fn next(&self, consts: &Self::Consts, action: &Self::Action) -> Option<Self>;

    fn within_bounds(&self, _: &Self::Consts) -> bool {
        true
    }

    fn without_dead_values(&self, _: &Self::Consts) -> Self {
        self.clone()
    }

    fn leads_to(_: &Self::Consts) -> Vec<LeadsTo<Self>> {
        Vec::new()
    }

    fn weakly_fair(&self, _: &Self::Consts, _: &Self::Action, _: &Self, _: &mut Vec<u16>) {}

    fn say(action: &Self::Action) -> String;
    fn scene(&self) -> String;
}

pub struct Config<M: Model> {
    pub name: &'static str,
    pub consts: M::Consts,
    pub rules: &'static [&'static str],
}

pub struct Options {
    pub threads: NonZeroUsize,
    pub every_value: bool,
    pub audit: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
    Error,
}

pub struct Finding {
    pub rule: &'static str,
    pub verdict: Verdict,
    pub path: Option<String>,
}

pub struct Outcome {
    pub findings: Vec<Finding>,
    pub distinct: Option<usize>,
    pub took: Duration,
}

pub trait Check {
    fn name(&self) -> &'static str;
    fn describe(&self) -> String;
    fn run(self: Box<Self>, options: &Options) -> Outcome;
}

struct Job<M: Model> {
    consts: M::Consts,
    starts: Vec<M>,
    beyond_bounds: AtomicUsize,
}

struct Node<M: Model> {
    job: &'static Job<M>,
    rules: &'static [&'static Rule<M>],
    at: Option<M>,
}

#[derive(Clone, Debug)]
enum Event<A> {
    Begin(usize),
    Act(A),
}

const BEGIN: u16 = u16::MAX;

impl<M: Model> Clone for Node<M> {
    fn clone(&self) -> Self {
        self.at(self.at.clone())
    }
}

impl<M: Model> PartialEq for Node<M> {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
    }
}

impl<M: Model> Eq for Node<M> {}

impl<M: Model> Hash for Node<M> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.at.hash(state);
    }
}

impl<M: Model> Node<M> {
    fn at(&self, at: Option<M>) -> Self {
        Self {
            job: self.job,
            rules: self.rules,
            at,
        }
    }

    fn without_dead_values(&self) -> Self {
        let live = |state: &M| state.without_dead_values(&self.job.consts);
        self.at(self.at.as_ref().map(live))
    }
}

impl<M: Model> Machine for Node<M> {
    type Event = Event<M::Action>;

    fn events(&self, out: &mut Vec<Self::Event>) {
        match &self.at {
            None => out.extend((0..self.job.starts.len()).map(Event::Begin)),
            Some(state) if state.within_bounds(&self.job.consts) => {
                let mut actions = Vec::new();
                state.actions(&self.job.consts, &mut actions);
                out.extend(actions.into_iter().map(Event::Act));
            }
            Some(_) => {
                self.job.beyond_bounds.fetch_add(1, Relaxed);
            }
        }
    }

    fn step(&self, event: Self::Event, cx: &mut Step<'_, Self>) -> Result<(), Disabled> {
        let next = match (&event, &self.at) {
            (Event::Begin(start), None) => self.job.starts.get(*start).cloned(),
            (Event::Act(action), Some(state)) => state.next(&self.job.consts, action),
            _ => None,
        };
        cx.replace(self.at(Some(next.ok_or(Disabled)?)));
        Ok(())
    }

    fn invariant(&self) -> Result<(), &'static str> {
        self.at.as_ref().map_or(Ok(()), |state| {
            self.rules
                .iter()
                .find(|rule| !(rule.holds)(state, &self.job.consts))
                .map_or(Ok(()), |rule| Err(rule.name))
        })
    }

    fn quiet(&self) -> Result<(), &'static str> {
        let stuck = |state: &M| M::MUST_NOT_DEADLOCK && state.within_bounds(&self.job.consts);
        if self.at.as_ref().is_some_and(stuck) {
            Err("Deadlock")
        } else {
            Ok(())
        }
    }
}

impl<M: Model> Fair for Node<M> {
    type Class = u16;

    fn fairness(&self, event: &Self::Event, next: &Self, out: &mut Vec<Fairness<u16>>) {
        match (event, &self.at, &next.at) {
            (Event::Act(action), Some(state), Some(next)) => {
                let mut classes = Vec::new();
                state.weakly_fair(&self.job.consts, action, next, &mut classes);
                out.extend(classes.into_iter().map(Fairness::Weak));
            }
            _ => out.push(Fairness::Weak(BEGIN)),
        }
    }
}

fn path<M: Model>(violation: &Violation<Trace<Node<M>>>, means: &str) -> String {
    let trace = violation.trace();
    let mut text = format!("{}: {means}\n", violation.rule);
    let scene = |text: &mut String, node: &Node<M>| {
        if let Some(state) = &node.at {
            let _ = writeln!(text, "       {}\n       {state:?}", state.scene());
        }
    };
    scene(&mut text, &trace.init);
    for (at, step) in trace.replay().steps().iter().enumerate() {
        let _ = match &step.event {
            Event::Begin(start) => writeln!(text, "{:>4}.  start {}", at + 1, start + 1),
            Event::Act(action) => {
                writeln!(text, "{:>4}.  {}  [{action:?}]", at + 1, M::say(action))
            }
        };
        scene(&mut text, &step.state);
    }
    match violation.cycle() {
        Some([]) => text.push_str("       and it stays there forever\n"),
        Some(cycle) => {
            text.push_str("       and then this repeats forever:\n");
            for event in cycle {
                if let Event::Act(action) = event {
                    let _ = writeln!(text, "       {}  [{action:?}]", M::say(action));
                }
            }
        }
        None => {}
    }
    text
}

impl<M: Model> Config<M> {
    fn begin(job: &'static Job<M>, rules: Vec<&'static Rule<M>>) -> Node<M> {
        Node {
            job,
            rules: Box::leak(rules.into_boxed_slice()),
            at: match job.starts.as_slice() {
                [only] => Some(only.clone()),
                _ => None,
            },
        }
    }

    fn search(
        node: Node<M>,
        options: &Options,
        properties: &[Property<'_, Node<M>>],
    ) -> Result<usize, klaw::Error<Trace<Node<M>>>> {
        let job = node.job;
        job.beyond_bounds.store(0, Relaxed);
        let unborn = usize::from(node.at.is_none());
        let every_value = options.every_value;
        let checker = klaw::checker(node).fingerprint();
        let checker = match options.audit {
            Some(states) => checker.audit_limit(states),
            None => checker,
        }
        .threads(options.threads)
        .quotient(
            move |node: &Node<M>| match M::DROPS_DEAD_VALUES && !every_value {
                true => node.without_dead_values(),
                false => node.clone(),
            },
        );
        let report = if M::HAS_LEADS_TO && !properties.is_empty() {
            checker.live(properties).map(|report| report.stats)
        } else {
            checker.check().map(|report| report.stats)
        };
        report.map(|stats| stats.distinct - unborn - job.beyond_bounds.load(Relaxed))
    }
}

impl<M: Model> Check for Config<M> {
    fn name(&self) -> &'static str {
        self.name
    }

    fn describe(&self) -> String {
        format!("{:?} {:?}", self.consts, self.rules)
    }

    fn run(self: Box<Self>, options: &Options) -> Outcome {
        let began = Instant::now();
        let mut leads = M::leads_to(&self.consts);
        assert!(
            M::HAS_LEADS_TO || leads.is_empty(),
            "leads_to needs HAS_LEADS_TO"
        );
        leads.retain(|lead| self.rules.contains(&lead.name));
        let find = |name: &&str| M::RULES.iter().find(|rule| rule.name == *name);
        let unknown =
            |name: &&&str| find(name).is_none() && !leads.iter().any(|lead| lead.name == **name);
        if let Some(name) = self.rules.iter().find(unknown) {
            panic!("{} names no rule {name}", self.name);
        }
        let mut left: Vec<_> = self.rules.iter().filter_map(find).collect();
        let starts = M::init(&self.consts);
        let job: &'static Job<M> = Box::leak(Box::new(Job {
            consts: self.consts,
            starts,
            beyond_bounds: AtomicUsize::new(0),
        }));
        let mut findings = Vec::new();
        let mut distinct = None;
        while !left.is_empty() {
            match Self::search(Self::begin(job, left.clone()), options, &[]) {
                Ok(states) => {
                    distinct = Some(states);
                    findings.extend(left.drain(..).map(|rule| Finding {
                        rule: rule.name,
                        verdict: Verdict::Pass,
                        path: None,
                    }));
                }
                Err(error) => {
                    let violation = error.into_violation().expect("the search is unbounded");
                    match left.iter().position(|rule| rule.name == violation.rule) {
                        Some(at) => {
                            let rule = left.remove(at);
                            findings.push(Finding {
                                rule: rule.name,
                                verdict: Verdict::Fail,
                                path: Some(path(&violation, rule.means)),
                            });
                        }
                        None => {
                            let stuck = path(&violation, "no action can happen here");
                            findings.extend(left.drain(..).map(|rule| Finding {
                                rule: rule.name,
                                verdict: Verdict::Error,
                                path: Some(stuck.clone()),
                            }));
                        }
                    }
                }
            }
        }
        for name in self.rules.iter().filter(|name| find(name).is_none()) {
            let mine: Vec<_> = leads.iter().filter(|lead| lead.name == *name).collect();
            let at = |node: &Node<M>, holds: &dyn Fn(&M, &M::Consts) -> bool| {
                node.at
                    .as_ref()
                    .is_some_and(|state| holds(state, &job.consts))
            };
            let properties: Vec<_> = mine
                .iter()
                .map(|lead| {
                    Property::leads_to(
                        *name,
                        move |node: &Node<M>| at(node, &lead.from),
                        move |node: &Node<M>| at(node, &lead.to),
                    )
                })
                .collect();
            let searched = Self::search(Self::begin(job, Vec::new()), options, &properties);
            distinct = distinct.or(searched.as_ref().ok().copied());
            let broken = searched.err();
            findings.push(Finding {
                rule: name,
                verdict: match &broken {
                    None => Verdict::Pass,
                    Some(_) => Verdict::Fail,
                },
                path: broken
                    .and_then(klaw::Error::into_violation)
                    .map(|violation| path(&violation, mine[0].means)),
            });
        }
        findings.sort_by_key(|finding| self.rules.iter().position(|rule| *rule == finding.rule));
        Outcome {
            findings,
            distinct,
            took: began.elapsed(),
        }
    }
}

pub fn keep(dir: &Path, label: &str, path: &str) {
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(dir.join(format!("{}.txt", label.replace(' ', "."))), path))
        .unwrap_or_else(|error| panic!("could not write to {}: {error}", dir.display()));
}
