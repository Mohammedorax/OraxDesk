# Operating limits (measured, not guessed)

Every number here came from a test or from the platform's documented behaviour,
and each one names what happens when it is reached. If a number changes, this
file changes with it; a limit nobody wrote down is a limit nobody plans for.

## Keepalive and dead-peer detection

| Platform | Idle | Interval | Probes | Window |
| --- | --- | --- | --- | --- |
| Windows | 15 s | 5 s | 10 (hardcoded since Vista) | **~65 s** |
| Linux / macOS | 15 s | 5 s | 3 (set by us) | **~30 s** |

`socket2` cannot set the probe count on Windows (`with_retries` is compiled out
there and `SIO_KEEPALIVE_VALS` carries only time and interval), so the Windows
number is not a choice this build can make. That is why the application-level
probes exist and matter more than the socket options:

- **VNC**: a 1×1 `FramebufferUpdateRequest` after 9 s of quiet; ten seconds
  without any answer ends the session as a timeout and the supervisor retries.
  A quiet desktop is healthy: it answers with a zero-rect update.
- **RDP**: a one-pixel `Refresh Rect` after one quiet tick (`PROBE_TIMEOUT`
  10 s), sent only when the server advertised `refreshRectSupport` and disabled
  for the session if the server answers with full repaints.

## SSH carriers

- **Authentication deadline**: the whole connect (KEX + auth), default 5 s,
  clamped 1–120 s. A server that completes KEX and ignores userauth fails; it
  does not hang.
- **Keepalive**: 5 s × 3 ≈ 15 s for an interactive/tunnelled carrier; 30 s × 3
  for the file sidecar, which is not watched by a human.
- **Input write deadline**: 20 s. A wedged write window can never wake on its
  own (it only wakes on `WINDOW_ADJUST`), so the timeout is the only exit.
- **Channels per connection**: OpenSSH's default `MaxSessions` is 10. A design
  that shares one carrier across sessions must budget channels or it will fail
  with "too many channels". This build dials one carrier per session, so the
  ceiling is the server's, not ours.

## Registry and directory

- **Free plan**: 100,000 Worker requests/day, 100,000 D1 rows written/day,
  5,000,000 rows read/day, 5 GB storage. Capacity at normal use is roughly
  5,000–8,000 devices active per day.
- **Number lookup**: unauthenticated, rate limited per client address.
  The Worker configuration adds separate Cloudflare Rate Limiting bindings for
  registration, number lookups, and invitation-code resolution. Counters are
  shared across isolates within a Cloudflare location and remain approximate.
  The local guard remains active in self-hosted configurations without bindings.
- **Address publication**: TTL one hour. A stale address is treated as no
  address (`GET /v1/devices/{id}/address` returns 404).
- **Registration**: once at start plus a 48-hour keep-alive; `last_seen_at` is
  NOT liveness.

**A Worker cannot report the account's daily usage by itself.** The counter
lives in Cloudflare's analytics, not in the D1 database the Worker owns, so a
"70% of quota" alert needs the GraphQL Analytics API with an account-scoped
token. Use `workersInvocationsAdaptive` filtered by script name and
`d1AnalyticsAdaptiveGroups` filtered by database ID. Worker requests include
health checks and retries. D1 row counts include indexes and maintenance;
neither dataset gives per-device usage on its own.

Baseline for the two complete days of 3–4 December 2026 (Asia/Aden), read via
Cloudflare GraphQL for the production Worker and its D1 database:

- Worker: 1,482 invocations, 0 invocation errors, CPU P95 3.6 ms,
  Worker execution-duration P95 125 ms across routes.
- D1: 1,314 read queries and 570 write queries, scanning 5,645 rows and
  writing 1,555 rows.

Worker duration excludes client network latency and does not establish a P95 for
individual operations such as resolving a code.

### Registry latency from external clients

Globalping HTTPS GETs on 5 December 2026 used six probes per operation and
country. Times below are client-observed total times in milliseconds
(DNS, connection, TLS, response and download). P95 is nearest-rank and equals
the slowest sample in each group of six.

| Operation | Germany P50 / P95 | United States P50 / P95 | Singapore P50 / P95 |
|---|---:|---:|---:|
| Health, all HTTP 200 | 116 / 167 | 261.5 / 378 | 285 / 484 |
| Existing QA number lookup, all HTTP 200 | 118 / 169 | 250 / 359 | 301 / 479 |
| Unknown number lookup, all HTTP 404 | 123.5 / 220 | 242.5 / 312 | 274 / 403 |

Raw measurements: [health](https://api.globalping.io/v1/measurements/2FOPzA2DUF5EIXqMc00021d5v),
[existing QA number](https://api.globalping.io/v1/measurements/22Yy8wzVOSrWLS2sZ00021d61),
and [unknown number](https://api.globalping.io/v1/measurements/2cUN6HIiPrYxfQAUs00021d5v).
The QA record is revoked; the public lookup still returns the record with its
revocation marker, without trying to connect to it. No real device number or
invitation code was shared with the probes.

Cloudflare Workers Observability also reported three successful creation
requests from Yemen over the preceding seven-day query window. Their Worker
wall time was 1,345 ms at the median and 1,368 ms at P95. The only successful
resolution in the query took 744 ms. The sample is too small to establish a
regional service-level result, and Worker wall time excludes the client network.

## Local resources

- **Log file**: `%APPDATA%\com.deskvncviewer.desktop\logs\oraxdesk.log`,
  rotated at 5 MiB with one previous file. Maximum ~10 MiB on disk.
- **Job table**: 64 handles, forgotten after seven days. The files themselves
  are never deleted by the app.
- **Desktop prefs**: `prefs.hideToolbar` is repaired once per install so an
  older install starts visible; the repair marker is separate from the value,
  so a deliberate hide still sticks.

## What to watch before a pilot

1. Worker requests/day against the 100k ceiling.
2. Address publication rate — a machine that stops publishing is unreachable
   and the inbox will say "no address published", not "offline".
3. Log file growth on machines left running for weeks (rotation caps it; a
   machine that writes faster than 5 MiB/hour for weeks would cycle it).

## Building on this Windows machine

The MSVC tools under `Microsoft Visual Studio\18\Insiders` ship without
`msvcrt.lib`, `oldnames.lib` and `legacy_stdio_definitions.lib`. The build does
not need hand-made stubs: the Community 2022 toolset has the complete set, and
pointing `LIB` at it is enough.

```powershell
$msvc = "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Tools\MSVC\14.44.35207\lib\x64"
$env:LIB = "$msvc;C:\Program Files (x86)\Windows Kits\10\Lib\10.0.26100.0\um\x64;C:\Program Files (x86)\Windows Kits\10\Lib\10.0.26100.0\ucrt\x64"
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo check --workspace --all-targets
```

Local builds also pass `--config` with `createUpdaterArtifacts: false` so no
updater signing key is needed; a release build must not use that override.
## Upgrading over a running sidecar

`dvv.exe` is installed by name, and Windows will not overwrite a running
executable. `dvv` stays resident: one holder per `dvv open`, one MCP server per
agent that spawned it. A silent (`/S`) or passive install therefore replaced
everything except `dvv.exe`, reported success, and left the OLD sidecar beside
the NEW application. The two halves are a protocol, so that mismatch presents
later as a tool answering wrongly rather than as an install that failed; it was
found on this machine by comparing the installed and built hashes after an
install that exited 0.

`src-tauri/windows/hooks.nsh` is the fix: `NSIS_HOOK_PREINSTALL` stops
`dvv.exe` by image name (both install locations, no elevation) before the files
are copied. An agent mid-task loses its MCP server and reconnects on its next
call; a stale sidecar is not recoverable that way.

After every install, compare the two hashes rather than trusting the exit code:

```powershell
(Get-FileHash "$env:LOCALAPPDATA\OraxDesk\dvv.exe").Hash
(Get-FileHash "target\release\dvv.exe").Hash
```

A mismatch means something held the file: check `Get-Process dvv` and reinstall.

## Continuous integration

Three workflows matter before a release, and two of them have a platform
constraint that is not obvious from their names.

- `CI` runs on every push: rustfmt, clippy with `-D warnings`, the tests for
  every crate and for the app, the frontend typecheck/tests/build, the Worker
  tests and `cargo audit`. It is the gate, so it is the first thing to look at
  when a push looks fine locally.
- `linux` builds the deb, rpm and AppImage. It must run on **ubuntu-24.04 or
  newer**: the app links `boundary-platform`, whose Linux capture binds
  PipeWire at build time, and `spa_video_info_raw` gained the fields `libspa`
  reads in PipeWire 1.2. Ubuntu 22.04 ships 0.3.48 and stops with "no field
  named flags in spa_video_info_raw". Fedora, the target, ships newer.
  Start it by hand with `gh workflow run linux`; without
  `TAURI_SIGNING_PRIVATE_KEY` it builds without updater artifacts rather than
  failing, and says so in the log.
- `Agents end to end` builds a real bundle, installs the agents and drives a
  machine. It has the same runner rule, for the same reason.

`cargo audit` reads `.cargo/audit.toml`. An accepted advisory needs a paragraph
saying why it is not reachable, not just an id: the zip entries are the model,
because "the archive is signature-checked before it is unpacked" is a claim
someone can check, while "we accept it" is not.
