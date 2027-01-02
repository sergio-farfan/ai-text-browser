# Security

atb works in a signed-in browser, so a security problem in it matters. Please report one privately: on
the repository's [Security tab](https://github.com/sergio-farfan/ai-text-browser/security), choose
**Report a vulnerability**. Do not open a public issue for it.

Say which version (`atb --version`), which Chrome and macOS, and the steps that show the problem. Leave
out real cookies, tokens and page content.

Fixes go into the latest version only. This is a one-person project, so there is no promised response time.

## What counts

- A web page that makes atb do more than the agent asked for, or sends control characters to the terminal.
- A session that reaches another session's tabs through the `browser_*` tools.
- A `browser_*` tool that opens a local file, uploads a file outside the allowed folders or a hidden
  one, or reads a password field.
- Text of a web page that an agent gets as if atb had written it.
- Another user of the same Mac who gets into the shared connection.

## What does not

These are known and described in the [README](README.md#security):

- A program that runs as you can use the approved connection.
- An agent with a shell can go around the limits of the tools.
- A web page can try to persuade an agent with its text.
