# Settings, renewals and estimates

## Config

`usage-widget config` creates and opens `config.toml` (in `$VISUAL`/`$EDITOR` if set):
`%APPDATA%\usage-widget\` on Windows, `~/Library/Application Support/usage-widget/` on
macOS. Restart the widget after editing.

```toml
refresh_mins = 5    # minutes between refreshes, minimum 1
opacity = 85        # window opacity, 20-100
precision = 0       # decimal places for percentages, 0-3
weekly_reset_date = false  # true = weekly reset as a date and time, not a countdown

[header]
clock_24h = false          # true shows "Wed 14:30" in the weekly reset date
reset_parentheses = true   # enclose the header date or countdown in parentheses
spacing_size = 8           # gap between header items in logical points (0–24, fractions allowed)

[copilot]
enabled = true      # false hides a service; same key under each

[claude]
enabled = true
api = true          # false = read Claude Code's cache only
browser_cookies = false  # macOS: read the claude.ai login cookie for the renewal date
# renewal_date = "2026-10-12"  # optional manual next billing date, including Windows
estimate = false    # estimate between percentage ticks from local logs; shown with ~

[codex]
enabled = true
estimate = false    # as for Claude
```

The widget ignores the `[antigravity]` section in older configuration files.

For the compact clock shown as `Wed 14:30`, set `weekly_reset_date = true` above
the first table and set `clock_24h = true` and `reset_parentheses = false` under
`[header]`. At three decimal places, `spacing_size = 6` leaves more room
for the percentage. These settings apply to the expanded widget on Windows and macOS.

`claude.renewal_date` uses your local calendar date and overrides browser lookup.
Update it after each renewal; the widget does not assume a monthly billing schedule.
An invalid or past date shows a note while usage meters keep working.

### Look up Claude's renewal date

Subscription plans only; usage-based plans with a monthly spend cap reset monthly and
show no lookup. When Claude's renewal date is missing, click the tiny circular-arrow
icon to the left of **Claude**. Once the date is shown, right-click **Claude** and choose
**Look up renewal** instead. The icon becomes a spinner
while a lookup is running, or turns red on failure; hover for details and click to retry.

On macOS the lookup opens the widget's own **Sign in to Claude** window. Sign in
there once; the session is kept in the widget's own website data store (on
macOS 13 and earlier, the widget's default store), separate from any browser
profile, and later lookups reuse it without showing the window's sign-in again.
The widget reads the subscription date from claude.ai, saves it as
`claude.renewal_date` in your config and applies it without restarting. No
Node.js, Chrome or Playwright is involved.

On Windows the lookup uses the Playwright helper described below. With Node.js and
Chrome (or Edge, when Chrome is not installed), it sets up the helper
automatically in `%LOCALAPPDATA%\usage-widget\renewal-helper`, opens the browser
for sign-in, and applies the saved date without restarting the widget.

To run the helper separately from this checkout:

```powershell
npm ci --prefix scripts
npm --prefix scripts run claude-renewal
```

The helper opens regular Chrome, or Edge when Chrome is not installed, with a
separate profile. Complete any verification
and sign in to Claude there on the first run. Playwright attaches only after the
Claude app opens; it does not run during verification or sign-in. The profile
remembers that session for future lookups. The helper checks the workspace
against Claude Code's account, reads the subscription date, and saves
`claude.renewal_date` in your config. Run it again
after each renewal; this is an on-demand lookup, with no extension or background
browser polling. Cancelled subscriptions, and a renewal date that has already
passed (for example while a payment is retried), leave the config unchanged.

The helper preserves existing settings, formatting and comments, and keeps the
first backup as `config.toml.before-renewal`. Unsupported TOML layouts are left
unchanged with an error. The browser profile, which holds the claude.ai session,
is stored in `claude-browser` in the local (not roaming) app data folder,
`%LOCALAPPDATA%\usage-widget\` on Windows; delete it to sign out. Use
`-- --browser msedge` to choose Edge;
`-- --config <path> --profile <directory>` allows separate test settings and login.

While the helper is open, its dedicated browser exposes a debugging endpoint to
local processes on this computer. It closes immediately after reading the date.
Widget lookups have a timeout and stop their processes when the widget closes;
right-click **Claude** to cancel an active lookup. Progress and failures
appear beside the renewal text. Estimated usage always shows at least two decimal
places so it cannot round up to the next reported percentage.

Installation has its own two-minute timeout. Each browser lookup gets a separate
budget, including five minutes for sign-in and a fresh minute for the workspace
API. Date-only renewals use calendar-day labels, including “today”, without
claiming a billing time. Fractional usage reported by a service is kept as-is;
local estimates apply only to whole-percent readings.

## API spend this week

Hover over a service name (the percentage in compact view) to see the plan and
what this computer's CLI use in the weekly window would have cost at API prices,
for example `Claude Pro ($12.34 API spend this week)`. The widget calculates
spend in the background on first hover and reuses it until the next successful
refresh. The `usage` command also calculates spend for its JSON output.

With `estimate = false`, routine refreshes skip the Claude Code and Codex CLI
logs. Enabling `estimate` still reads them for fractional percentages. Spend
covers only local CLI use, with Codex priced at the rate card's credit price.

## Credentials

Reuses the CLIs' stored credentials; never writes them.

| Service | Credential |
| --- | --- |
| Copilot | `gh auth token`, `GITHUB_TOKEN` or `GH_TOKEN` |
| Claude | `~/.claude/.credentials.json` (macOS: keychain) |
| Codex | `~/.codex/auth.json` |

API endpoints are undocumented.

### Claude Code status line

For live Claude 5-hour and weekly usage, the widget needs your Claude Code status
line to save its input. Add these lines to the start of your status line script,
then use `$INPUT` wherever the script previously read stdin:

```bash
INPUT=$(cat)
case "$INPUT" in *'"five_hour"'*) printf '%s' "$INPUT" > ~/.claude/usage-widget-statusline.json;; esac
```

This updates usage as you use Claude Code, without extra requests. Without it,
the widget uses cached data and polls at most every 3 minutes, subject to rate limits.

Estimates only cover local logs; Claude needs a few percentage ticks to calibrate.
With `estimate = true`, daily JSONL history retains readings, token counts,
calibration and predictions for 30 days. It excludes conversations and
credentials. See [estimate history](estimate-history.md) for paths, token
totals and replay rules.
Optional Claude renewal cookies come from Chrome, Arc, Brave or Edge on macOS,
with a keychain access prompt on first use. If a token expires, run `claude` or
`codex` once; the widget picks up the new token on its next refresh.
