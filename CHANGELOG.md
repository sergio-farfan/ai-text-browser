# Changelog

## 0.2.1, 1 January 2027

- `atb stop` says "Stopped" only when every connection has ended and every kept approval is deleted.
  Otherwise it names what is left and fails. A session that comes back while it runs has to ask again.
- `atb status` and `atb watch` no longer say that nobody is connected when they could not look.
- A page can no longer write lines that pass for messages of atb: page text starts below a line that
  says so, and questions, names of downloads, tab titles and options come in quotes, on one line.
- Uploads: files that Finder hides are refused, like those with a dot in front. A starting folder that
  is hidden itself, or anywhere in a dot folder of the home folder such as `~/.ssh`, no longer counts;
  `--files DIR` allows it by name.
- The tools say which of them are safe to repeat (`idempotentHint`).
- Corrected: how long Chrome 162 remembers an approval, and what reaches the model.

After the update run `atb stop` once, and start the sessions again that use atb: different versions do
not share a connection.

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
