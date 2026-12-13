# usage-widget

A small always-on-top Windows and macOS widget that shows how much of your GitHub Copilot,
Claude and Codex allowance you have used.

| Business plans | Personal subscriptions |
| --- | --- |
| <img width="250" alt="Copilot, Claude and Codex business plans, each showing dollars spent against its limit, with a total" src="docs/business-plans.png" /> | <img width="250" alt="Claude and Codex personal plans, each showing 5-hour and weekly usage, with the window that will run out first highlighted and its reset countdown" src="docs/personal-plans.png" /> |

Minimized:

<img width="182" alt="Minimized widget: one line with each service's logo and percentage" src="docs/minimized.png" />

## Install

Download `usage-widget.exe` from the
[latest release](https://github.com/pepsi-enjoyer/usage-widget/releases/latest), put it
somewhere permanent and run it. To start it at login, run `usage-widget --startup`
once (`--no-startup` undoes it).

Or build it with [Rust](https://rustup.rs):

```
cargo install --git https://github.com/pepsi-enjoyer/usage-widget
```

It updates itself from new releases.

## Setup

There is nothing to log in to. The widget uses the logins your CLIs already have:

- **Copilot:** the GitHub CLI (`gh auth login`)
- **Claude:** Claude Code (`claude`)
- **Codex:** the Codex CLI (`codex`)

Services appear when the widget finds a supported plan or quota. If a token expires, the widget
says so; run that CLI once and it picks the new token up. Right-click > **Refresh** > **Claude**
or **Codex** does that for you: it runs a one-line prompt on the cheapest model, which uses a
little of your allowance, then refreshes.

## What it shows

- **Business plans** (Copilot Business/Enterprise, Claude Team/Enterprise, ChatGPT
  Business/Enterprise): dollars spent against your limit, with a total at the bottom.
- **Personal plans** (Claude Pro/Max, ChatGPT Plus/Pro): your 5-hour and weekly usage.
  The one you will run out of first is highlighted, the bar shows it, and the timer
  counts down to when it resets. Copilot Pro shows its monthly allowance.

Bars go green, yellow and red as you use more. Hover a service name for its plan,
renewal date, exact reset times and additional caps. Click Copilot, Claude, or Codex to open its usage page.

Optional local estimates fill in the fraction between percentage ticks and show
`~`. The widget keeps the same compact layout and widens only when decimals need
more room.

For Google Antigravity quotas, run `/usage` in the interactive Antigravity CLI.
[Google's quota command](https://antigravity.google/docs/cli/commands/usage)

## Using it

- Drag from anywhere on the widget, including service names and buttons. Click
  without dragging to use them. The widget remembers its position.
- Right-click to refresh all or a visible service under **Refresh**, minimize, show
  or hide services under **Show**, open usage pages under **View usage**, resize,
  check for updates, edit config, or quit.
- On macOS, the menu bar menu also hides and shows the widget.
- Hover a red error to see the full message.
- Hover a personal plan's countdown, or a window's percentage or label, to see when
  that window resets.
- `usage-widget usage` prints the same numbers as JSON without opening a window.
  The [usage-widget skill](skills/usage-widget/SKILL.md) lets agents read it.

Run `usage-widget config` to edit refresh interval, opacity, percentage precision
and provider settings. Claude renewal lookup and local estimates are optional;
see [settings, renewals and estimates](docs/usage-details.md).

`usage-widget usage` prints subscription usage as JSON without opening a window.
`usage-widget prices` prints the estimator's token rates per model. The
[usage-widget skill](skills/usage-widget/SKILL.md) exposes both to agents.

Environment variables override the matching config settings:

| Variable | Does | Default |
| --- | --- | --- |
| `USAGE_WIDGET_REFRESH_MINS` | Minutes between refreshes | `5` |
| `USAGE_WIDGET_OPACITY` | Window opacity, 20-100 | `85` |
| `USAGE_WIDGET_AUTO_UPDATE` | `0` turns off automatic updates | on |

## Performance checks

Run `python scripts/verify_perf.py` on Windows or `python3 scripts/verify_perf.py`
on macOS to check scanner CPU time, peak RAM and refresh time in the background.
The [performance checks](docs/performance.md) use synthetic data and no model calls.

The [Windows drag check](docs/drag-performance.md) measures movement and drawing
in a hidden window without moving the pointer or taking focus.

## Notes

The usage numbers come from the same endpoints the CLIs and web settings pages use.
Logos are from [Simple Icons](https://simpleicons.org) (CC0). The marks belong to their owners.
