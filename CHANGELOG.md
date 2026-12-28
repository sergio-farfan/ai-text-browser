# Changelog

## 0.2.0, 27 December 2026

- One Allow click for all sessions: a background process keeps the approved connection to Chrome until
  Chrome quits or `atb stop` runs.
- Every agent session has its own tabs, downloads and references. They close when the session ends.
- `atb status` shows who is connected, `atb watch` shows an agent's tabs and lets a person take over,
  `atb stop` ends every connection.
- Ready for the approval that Chrome 162 will remember for 30 minutes. Tested only against a simulated
  Chrome so far.
- `atb --agent` no longer shares its window with MCP sessions. Use `atb watch`.
- MIT licence and a disclaimer.

## 0.1.0, 27 December 2026

- First version: hidden tabs in the running Chrome, pages as text with references, an MCP server with 17
  `browser_*` tools, `atb ctl` for the shell, a skill for agents, and a terminal browser for people.
