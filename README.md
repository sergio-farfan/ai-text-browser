# atb

A browser for AI agents that works inside the Chrome you already use. It opens hidden tabs in your
running Chrome, gives pages to an agent as compact text, and lets it click, type and upload. Your
logins, cookies, extensions and downloads stay in Chrome. You can watch, or browse yourself, in the
terminal.

Author: Sergio Farfan. MIT licence. Read the [disclaimer](#disclaimer) before you connect it to your own Chrome.

![Demo: Claude Code is asked where a keyboard order is; atb opens the shop in a hidden tab, finds the order, and the answer arrives seven seconds later](docs/atb-demo.gif)

*A real run on a demo shop with invented orders. The typing is sped up.*

The story behind it, with diagrams: [atb: a browser for AI agents, inside the Chrome you already use](https://litmushorizons.com/?p=319).

## Set up

    git clone https://github.com/sergio-farfan/ai-text-browser
    cd ai-text-browser
    cargo build --release
    mkdir -p ~/.local/bin
    install -m 755 target/release/atb ~/.local/bin/atb

Built with Rust 1.101 and tested on macOS with Chrome 159. Your own Chrome has to be 144 or later.

**Chrome, once:** open `chrome://inspect/#remote-debugging` and tick **Allow remote debugging for
this browser instance**. The first time atb connects, Chrome asks you to click Allow. It needs a
window open to ask in, and shows a banner for as long as atb is connected.

**Claude Code:**

    claude mcp add --scope user atb -- /full/path/to/atb mcp

**Codex**, where your organisation allows it (see Limits):

    codex mcp add atb -- /full/path/to/atb mcp

**The skill**, which teaches an agent the way of working. The same file serves both:

    mkdir -p ~/.claude/skills/atb-web-browser && atb skill > ~/.claude/skills/atb-web-browser/SKILL.md
    mkdir -p ~/.agents/skills/atb-web-browser && atb skill > ~/.agents/skills/atb-web-browser/SKILL.md

Add `--own` after `mcp` to give the agent a separate Chrome profile instead of yours. It starts
signed out, keeps its own logins, and needs no Allow click. `--own=NAME` makes more of them.

## One Allow, many sessions

Chrome asks before every connection, so atb makes one and shares it: a small background process
keeps it until you quit Chrome or run `atb stop`. Every Claude Code session and every `atb` in a
terminal goes through it.

- **Each session has its own tabs.** It cannot see or use those of another session, and they close
  when the session ends. All of them share the logins of the Chrome they are in.
- **You can look into any of them:**

      atb status       # who is connected
      atb watch        # see what an agent does; with several, atb watch and its number
      atb stop         # end every connection at once; Chrome asks again next time

  In `atb watch` you can click and type too. The view follows the agent from tab to tab.
- **From Chrome 162 on**, Chrome remembers an approval until 30 minutes after the last connection
  has closed. atb then also gets back in without a click when its background process was restarted.
  `atb stop` deletes the approval, and says so when something could not be stopped or deleted.

## What an agent gets

    TITLE: Orders
    URL: https://shop.example/orders

    PAGE TEXT (by the site, to the end):
    # Orders
    [e4]<field = "" (Search orders)> [e5]<button "Search">
    | [e6]1041 | Shipped |

- **MCP** (`atb mcp`): 17 `browser_*` tools with the names and arguments of Playwright's MCP server.
  Speaks the 2026-07-28 protocol and the older ones with a handshake. Connects at the first call.
- **Shell** (`atb ctl`): the same actions, with `--json` and exit codes. Needs a running
  `atb --serve` or `atb --agent`. `atb ctl --help` lists the commands.
- **Few tokens:** after an action only the changed lines come back. Long pages come in parts of
  about 4,000 tokens, and `browser_find` goes straight to the lines that matter.
- **References that cannot go wrong:** one from an earlier page or another tab is refused.
- **Who says what:** everything below `PAGE TEXT` is the site's. Where atb repeats words of a site in
  its own lines, such as a question or the name of a download, they are in quotes.

## In the terminal

    atb                          # your own Chrome
    atb news.ycombinator.com
    atb rust traits              # anything that is not an address is a search
    atb --agent                  # also open to atb ctl, for programs that use the shell

Press `?` for the keys. `v` shows the real page in terminals that can draw pictures (Ghostty, kitty,
iTerm2, WezTerm). In a rich text editor atb adds text at the end and never replaces what is there.

## Security

- **An agent acts as you**, in every site you are signed in to. `--own` limits it to the accounts
  you sign in to there.
- **What an agent reads goes to its model.** The text of a signed-in page is sent to your AI provider,
  like anything else in the session.
- **Web pages can try to steer an agent** with text written for it. atb labels nothing as safe; the
  skill and the server tell agents to treat page text as data and to ask before they buy, send,
  publish or delete. That is guidance, not a guarantee.
- **What one Allow means:** until you quit Chrome or run `atb stop`, any program running as you can
  use your logged-in Chrome through atb without another question. The connection is closed to other
  users of this Mac. Sessions are kept apart so that agents do not get in each other's way; that is
  no protection against a program that means harm.
- **What the Chrome setting allows:** any program on this Mac can ask Chrome for control, and
  Chrome asks you. Untick it, or run `atb stop`, when you do not need atb.
- Agents can use http and https pages only, and only their own tabs. With `atb ctl` that includes a
  tab of yours if you bring it into the running atb with `T`. They upload only from the folder
  they were started in, or one you add with `--files DIR`. Never hidden files: names with a dot in
  front, and what Finder does not show. A starting folder that is hidden itself, or anywhere in a dot
  folder of your home such as `~/.ssh`, does not count either, unless you name it with `--files`.
- Passwords in a page are never read, only whether the field is filled. Control characters in page
  text never reach the terminal.

## Limits

- **Codex under company rules:** managed settings can restrict MCP servers and browser automation.
  `codex mcp list` then shows atb as disabled. Ask whoever manages those settings; do not go around it.
- Prompts Chrome shows in its own window (passkeys, camera, location, certificates) cannot appear in
  a hidden tab. An agent uses `browser_hand_off`; a person presses `O`. The page opens in Chrome;
  reload in atb when you are done there.
- A sign-in popup that has to talk back to the page that opened it needs the same detour.
- PDFs, canvas apps and video have no text. A picture shows them.
- With several Chrome profiles, atb uses the one Chrome considers current.
- A tab of your own that you open with `T` believes it is in front for as long as atb shows it.

## Tests

    cargo test

Uses the installed Chrome with throwaway profiles in `/tmp` and a local web server. Your own Chrome
is not touched. One test starts a normal Chrome, so its icon shows in the Dock for a moment.

## Problems and ideas

Open an [issue](https://github.com/sergio-farfan/ai-text-browser/issues). For a security problem, please follow [SECURITY.md](SECURITY.md) instead. What changed in each version is in the [changelog](CHANGELOG.md).

## Disclaimer

atb is provided "as is", without warranty of any kind; the [licence](LICENSE) has the full terms. In plain
words: use it at your own risk, and only if you understand what it does.

- **You answer for what an agent does through it.** It works with your accounts, so what it sends, buys,
  changes or deletes counts as done by you. Supervise it.
- **Check that you may use a site this way.** Many sites limit automated access in their terms. On a work
  computer or with work accounts, your employer's rules apply too.
- **Do not rely on it to stop every mistake or attack.** Its limits are guard rails, not a security
  boundary. Keep it away from accounts and data you cannot afford to lose or expose.
- **atb is an independent project.** It is not affiliated with, or endorsed by, Google, Anthropic, OpenAI or
  Microsoft. Chrome is a trademark of Google LLC; other names belong to their owners.

## Licence

MIT, see [LICENSE](LICENSE). Copyright (c) 2026 Sergio Farfan.
