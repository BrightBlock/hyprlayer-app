---
name: design-critic
description: Have a fresh agent that sees only the screenshots look for obvious design mistakes in a UI change, then sort what it finds into fix, ask or drop. Use for any change a user can see, once its captures exist and before the owner sees them.
---

# Design critic

Whoever built, reviewed or briefed a screen knows why it looks as it does, and stops seeing what is wrong with it. So the
critic is a new agent that gets the pictures and nothing else.

## 1. Collect the pictures

One for each state the change can be in: normal, empty, no results, loading, error, one item, too many items, very long
text, disconnected, and dark and light where they differ. Use believable data. A state with no picture is a finding.

They come from a gpui scenario's render captures (`grep -rn HYPRLAYER_CAPTURE_ crates/hyprlayer-e2e/tests` lists them) or from
[verify-hyprlayer](../verify-hyprlayer/SKILL.md). Copy them to an empty temp folder as `1.png`, `2.png`: a name like
`after-fix.png` gives the answer away.

## 2. Run the critic

Start a new read-only agent (in Claude Code, `Explore`), never a fork, on a different model from the builder's where you can.
Send the prompt below and nothing else: no goal, diff, brief or reason. For each picture add one sentence on what the user was
doing. If you are explaining the screen, cut it.

```text
You are using this desktop app for the first time, and you have something to get done. Below are pictures of its
screen, each with what you were doing. Open only these files. Don't read code, docs, git history or any other file,
and change nothing.

<path>: <You opened …, chose … and typed ….>

For each picture, first say in one line what state the screen is in and what you would want to do next.
Then go over the whole screen:
- Every control: what would it do right now, in this state? Does something else on screen already do that? Would you
  miss it if it were gone?
- Every line of text and every number: is it about your situation, or about how the app works inside? What would you
  take it to mean? Does it agree with the rest of the screen?

Report only what you would trip over or ask about, worst first, at most 8 per picture. None is a fine answer. For each:
- Element: what and where
- Problem: what goes wrong for you
- Fix: the smallest change that solves it
- Certainty: high if the picture alone proves it, medium if it depends on something you can't see, low if it is taste
```

## 3. Sort the findings

Check each one against the picture, then the code. "It is there because…" explains a finding, it doesn't answer it.

Drop what goes against a decision already made:
- No explanatory subtext: titles stand alone. A card gets one short line.
- Merge order is the number alone, with no text label.
- Buttons and text state facts plainly.
- No native alerts: every confirm is an in-app dialog.
- The dashboard's expressive effects are on purpose.
- Keyboard focus is a soft fill, never a ring. A 3px bar on the left marks the row the arrow keys are on (ADR-0006).
- A sidebar critter's colour only tells workstreams apart (ADR-0006).
- Render captures leave out the window's own buttons and title bar (ADR-0013).

End with this list, each finding in one place:
- **Fix:** obvious, and inside this change. Fix it, take the picture again and run a new critic on it.
- **Ask the owner:** taste, new UI, or outside this change. One short question each.
- **Drop:** against a decision above, or wrong. Say which.
