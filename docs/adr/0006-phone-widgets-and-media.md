# ADR 0006: Phone widgets and media control

## Context
Milestone 6 adds widgets to the phone page: what is playing on the PC (with controls), system rings, a clock and a battery widget. Most of it only reads `/proc` and `/sys`, like the telemetry bar does today. Media is different. It runs a program (`playerctl`) and lets the phone change state on the PC (pause, skip). The cover image also means the server reads a local file whose path comes from another process. So media gets a written design before code, as the auth and admin changes did (ADR 0002, 0003).

On Linux, players publish what they play over MPRIS (D-Bus). `playerctl` is the standard CLI for it, and it is already on the target machine. Covers come as `file://` paths (Firefox, Zen, Chromium) or `https://` URLs (Spotify). The phone page has CSP `img-src 'self' data:`.

## Decision
1. **Built-ins, not `[[actions]]`.** Media is a small fixed feature in `src/media.rs`. It is not a set of deck buttons: the widget needs parsed fields, not raw output, and the phone must not depend on people writing the right `playerctl` lines in `config.toml`. Every argv is a constant in the code. Nothing from the request ever reaches a command line or a file path.

2. **Config.** A new `[widgets]` table. The new widgets are off by default:
   ```toml
   [widgets]
   media = false    # Now Playing card and its controls
   clock = false    # PC clock and uptime
   battery = false  # battery level and charging state; hidden when the PC has no battery
   order = ["media", "system", "clock", "battery", "quotas"]
   ```
   `system` (the existing telemetry, shown as rings from M6-5) stays on as today. `quotas` keeps its own `[quotas]` switches. `order` rejects unknown names, and widgets left out of it are appended in the default order.

3. **Reading what plays.** `GET /api/media` runs `playerctl metadata --format <F>`. `F` is a fixed template whose fields are separated by U+001F, a character that does not appear in titles: status, player name, artist, title, album, position and length (microseconds), art URL. There is no `--player` flag. `playerctl` picks the player, and `playerctld` (when running) makes it the most recently active one. Timeout 2 s, `kill_on_drop`, and stderr discarded. Results are cached for 2 s, so several phones polling start one process at most.
   - Response: `{available: true, status, player, title, artist, album, position_s, length_s, has_art}`, or `{available: false, reason}` where `reason` is a fixed string (`"no player"`, `"playerctl not installed"`, `"unavailable"`).
   - The art path or URL is never in the JSON, only `has_art`.

4. **Controls.** `POST /api/media/{cmd}` with `cmd` in `previous | play-pause | next`. A `match` maps each one to a constant argv (`playerctl previous`, …), and anything else is 404. The routes live in the existing protected router, so they get the session check and the same-origin check on POST like `[[actions]]`. One command runs at a time with a 2 s timeout. The reply is 204, and the phone then refetches `/api/media`. No volume, seek or player switching in this milestone.

5. **Album art.** `GET /api/media/art` takes no parameters. The phone may add a cache-busting query, which the server ignores. The server uses the art URL from the cached metadata and serves it only if all of these hold:
   - the scheme is `file://` (percent-decoded to a path);
   - the path is a regular file after following links;
   - the file is at most 2 MB;
   - its first bytes are PNG, JPEG or WebP.

   The response carries `Content-Type` from those bytes, `X-Content-Type-Options: nosniff` and `Cache-Control: no-store`. Every failure is a bare 404. `http(s)` covers are not shown: the server makes no outbound requests for them, the CSP stays unchanged, and the phone shows a placeholder.

6. **Polling.** The phone polls `/api/media` every 5 s while the page is visible and the widget is on. It advances the progress bar locally between polls and refetches once right after a control tap. `/api/status` stays at 10 s. Both stop while the page is hidden, using the existing `visibilitychange` pattern.

7. **Clock and battery widgets.** Two separate widgets with their own switch and place in `order`. The clock uses the server's clock and `/proc/uptime`; the battery reads `/sys/class/power_supply` (type `Battery`, skipping device batteries such as mice). Neither runs a command, so no new boundary.

## Alternatives considered
- **Media as `[[actions]]` templates.** No parsed fields for a widget, and correctness depends on hand-written config. Rejected.
- **Talking to D-Bus directly (`zbus`).** It avoids the `playerctl` runtime dependency but adds a large crate for what one CLI call does. We can revisit it if `playerctl` proves unreliable.
- **Loosening CSP to `img-src https:`** so Spotify covers load on the phone. Rejected: the page could then load arbitrary remote images, and the phone would contact third parties on every track change.
- **Proxying `https` covers through the server.** Rejected for now: it adds outbound requests and an SSRF surface for a cosmetic gain.

## Consequences
- A paired phone can pause and skip music on the PC. That is less than it can already do with deck actions.
- Any local process can publish an MPRIS player whose art points at an arbitrary file. With the checks above, that can only reveal images of 2 MB or less, and only to an already-paired phone. Accepted.
- `playerctl` becomes an optional runtime tool, like `nvidia-smi`. Without it the widget shows "playerctl not installed". `koudai doctor` should report it.
- Media is Linux-only (MPRIS). On other systems `/api/media` answers `{available: false}`.
- Tests: parser fixtures, art validation cases (non-image, oversized, directory, missing, `https`), and route guards (no session, cross-origin POST, unknown command).
