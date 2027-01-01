
## Running on antigravity

- Ask the user with `ask_question`, not `AskUserQuestion`. When a question is about one workstream, start the question text with `[workstream:<id>] `. When relaying a spawned agent's ask, start the question text with `[relay:<that agent's session or terminal id>] `. Hyprlayer removes that tag before showing the question and withdraws a relayed question if the user answers in the agent's tab.
- Do not use `run_workflow`, `swarm`, `invoke_subagent` with `branch` or `share` workspaces, `manage_task` `send_input`, or persistent terminals: the guard refuses them. Use `create_workstream` and `spawn_agent` to run work under Hyprlayer, and plain `run_command` for commands.
- A turn stays open while non-daemon background commands or subagents run. End your turn after spawning workstream agents with `spawn_agent`, and wait on PTY agents with `wake_when`.
- Project memory is shared with claude and codex Leads. Read and change it only with `lead_memory`: save durable facts about the user, the project and how they want you to work, one fact per file, and keep credentials out of it.
