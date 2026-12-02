//! `fmDraft.ts`: property edits as a draft against the file's frontmatter, or the raw block.

use std::collections::BTreeMap;

use hyprlayer_core::docs::frontmatter::{FmPatch, FmValue, Frontmatter};
use hyprlayer_core::runtime::library::FrontmatterEdit;

use crate::features::files::editor::Head;

/// `SCHEMA_KEYS`, in core's order, which is the properties' order too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Field {
    Title,
    Type,
    Date,
    Status,
    Ticket,
    Project,
    Scope,
    Tags,
    Author,
    Related,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Str(String),
    List(Vec<String>),
}

impl Value {
    pub fn str(&self) -> &str {
        match self {
            Value::Str(s) => s,
            Value::List(_) => "",
        }
    }

    pub fn list(&self) -> &[String] {
        match self {
            Value::List(l) => l,
            Value::Str(_) => &[],
        }
    }

    fn empty(&self) -> bool {
        match self {
            Value::Str(s) => s.trim().is_empty(),
            Value::List(l) => l.is_empty(),
        }
    }
}

impl Field {
    pub const ALL: [Field; 10] = [
        Field::Title,
        Field::Type,
        Field::Date,
        Field::Status,
        Field::Ticket,
        Field::Project,
        Field::Scope,
        Field::Tags,
        Field::Author,
        Field::Related,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Field::Title => "title",
            Field::Type => "type",
            Field::Date => "date",
            Field::Status => "status",
            Field::Ticket => "ticket",
            Field::Project => "project",
            Field::Scope => "scope",
            Field::Tags => "tags",
            Field::Author => "author",
            Field::Related => "related",
        }
    }

    fn list(self) -> bool {
        matches!(self, Field::Tags | Field::Related)
    }

    fn empty(self) -> Value {
        if self.list() {
            Value::List(Vec::new())
        } else {
            Value::Str(String::new())
        }
    }

    /// The indexed value, which for title, type and date may come from the path.
    fn indexed(self, fm: &Frontmatter) -> Value {
        let s = |v: &Option<String>| Value::Str(v.clone().unwrap_or_default());
        match self {
            Field::Title => s(&fm.title),
            Field::Type => s(&fm.doc_type),
            Field::Date => s(&fm.date),
            Field::Status => s(&fm.status),
            Field::Ticket => s(&fm.ticket),
            Field::Project => s(&fm.project),
            Field::Scope => s(&fm.scope),
            Field::Author => s(&fm.author),
            Field::Tags => Value::List(fm.tags.clone()),
            Field::Related => Value::List(fm.related.clone()),
        }
    }

    fn in_file(self, head: &Head) -> bool {
        head.keys.iter().any(|k| k == self.key())
    }

    /// `fileValue`: only a key the file holds counts, never the path-derived title, type or date.
    pub fn file_value(self, head: &Head) -> Value {
        if self.in_file(head) {
            self.indexed(&head.meta.fm)
        } else {
            self.empty()
        }
    }

    /// `placeholder`: the path-derived value of a key the file lacks.
    pub fn placeholder(self, head: &Head) -> Option<String> {
        (!self.in_file(head))
            .then(|| self.indexed(&head.meta.fm))
            .and_then(|v| match v {
                Value::Str(s) if !s.is_empty() => Some(s),
                _ => None,
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    Set(Value),
    Remove,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft(BTreeMap<Field, Entry>);

impl Draft {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn edited(&self, field: Field) -> bool {
        self.0.contains_key(&field)
    }

    pub fn fields(&self) -> impl Iterator<Item = Field> + '_ {
        self.0.keys().copied()
    }

    /// `fieldValue`.
    pub fn value(&self, head: &Head, field: Field) -> Value {
        match self.0.get(&field) {
            None => field.file_value(head),
            Some(Entry::Remove) => field.empty(),
            Some(Entry::Set(v)) => v.clone(),
        }
    }

    /// `setField`: back to the file's value drops the key; emptying a key the file holds removes it.
    pub fn set(&mut self, head: &Head, field: Field, next: Value) {
        if field.file_value(head) == next || (next.empty() && !field.in_file(head)) {
            self.0.remove(&field);
        } else if next.empty() {
            self.0.insert(field, Entry::Remove);
        } else {
            self.0.insert(field, Entry::Set(next));
        }
    }

    /// `toPatch`.
    pub fn patch(&self) -> FmPatch {
        let (set, remove) = self.0.iter().fold(
            (Vec::new(), Vec::new()),
            |(mut set, mut remove), (field, entry)| {
                match entry {
                    Entry::Remove => remove.push(field.key().to_string()),
                    Entry::Set(Value::Str(s)) => {
                        set.push((field.key().to_string(), FmValue::Str(s.clone())))
                    }
                    Entry::Set(Value::List(l)) => {
                        set.push((field.key().to_string(), FmValue::List(l.clone())))
                    }
                }
                (set, remove)
            },
        );
        FmPatch { set, remove }
    }

    /// `presentKeys`: the file's keys as the draft leaves them.
    pub fn present(&self, head: &Head) -> usize {
        let file = head
            .keys
            .iter()
            .filter(|k| {
                !self
                    .0
                    .iter()
                    .any(|(f, e)| f.key() == *k && *e == Entry::Remove)
            })
            .count();
        let added = self
            .0
            .iter()
            .filter(|(f, e)| **e != Entry::Remove && !f.in_file(head))
            .count();
        file + added
    }
}

/// Property edits or the raw block, never both: `RawFrontmatter` waits on an empty draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FmEdit {
    Fields(Draft),
    Raw(String),
}

impl Default for FmEdit {
    fn default() -> Self {
        FmEdit::Fields(Draft::default())
    }
}

impl FmEdit {
    pub fn draft(&self) -> Option<&Draft> {
        match self {
            FmEdit::Fields(d) => Some(d),
            FmEdit::Raw(_) => None,
        }
    }

    /// What the save sends beside the body, `None` with nothing pending.
    pub fn pending(&self, head: &Head) -> Option<FrontmatterEdit> {
        match self {
            FmEdit::Fields(d) if d.is_empty() => None,
            FmEdit::Fields(d) => Some(FrontmatterEdit::Patch(d.patch())),
            FmEdit::Raw(text) if lf(text) == lf(head.raw.as_deref().unwrap_or("")) => None,
            FmEdit::Raw(text) => Some(FrontmatterEdit::Raw(text.clone())),
        }
    }
}

fn lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}
