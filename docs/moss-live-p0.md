# MOSS Live screen probe

This standalone experiment checks whether MOSS Live can remember a temporary
notification and locate a named GUI button in the same call. It has no desktop
permissions or actuator. It does not change DeskDive routing or implement a
production adapter.

Use Python 3.11+, uv, and FFmpeg with libvpx. The optional synthesized questions
use macOS `say` with the Tingting voice. Run from the repository root. Each run
requires a new output directory. The first invocation of uv may fetch the
Python packages declared in the script.

## Offline

```sh
uv run scripts/moss_live_p0.py --out target/moss/example
uv run --no-project --with 'pillow>=11,<13' --with 'websockets>=15,<17' python scripts/test_moss_live_p0.py
```

The output includes a VP8 clip in an IVF container, the transient and final
screens as PNGs, and result.json with the ground truth and clip checksum.
The test suite decodes the clip to verify the flash window, checks the wire
header and coordinate scoring, and verifies that offline mode does not access
credentials or open a model connection.

## Opt-in live run

Set MOSS_API_KEY in the environment or provide a private, single-line
`~/.config/deskdive/moss-p0.key` file (mode 600). Live calls may incur charges.
Only the synthetic fixture, task instructions, tool schema and generated
audio (silence or synthesized speech) leave the machine. No microphone, camera
or real screen data is used. Do not commit result files.

```sh
uv run scripts/moss_live_p0.py --live --voice --seed 149 --out target/moss/onset
uv run scripts/moss_live_p0.py --live --voice-after --seed 149 --out target/moss/late
uv run scripts/moss_live_p0.py --live --seed 149 --out target/moss/text
uv run scripts/moss_live_p0.py --live --voice --seed 152 --small --flash-frames 3 --out target/moss/small
```

Each run opens a fresh MOSS-Live-1.1 WebSocket. The client negotiates VP8,
sends the screen as tagged binary frames at 5 fps, and requests a 250 ms
server sampling interval. It sends 16 kHz mono PCM in 20 ms chunks. Playback
acknowledgment is server-managed. The probe counts incoming audio bytes and
records transcript snapshots. Once the first report arrives it closes the
session without executing the tool or waiting for a complete spoken answer.

The temporary code appears one second into the stream. The default flash
lasts two seconds. The last static second repeats until the response or
timeout. In voice mode the question starts at flash onset. Both voice-after
and text start after the clip. Text uses conversation.item.create followed
by response.create. The different turn triggers and question durations
make these exploratory comparisons, not a controlled modality benchmark.

## Interpretation

The prompt names a button but omits the digits, document number and geometry.
The report_screen tool returns those predictions. The script maps normalized
coordinates to pixel centers using width minus one and height minus one, then
checks the inclusive button bounding rectangle. A hit measures geometric
accuracy only. It does not prove that a desktop click would be delivered.
Check code_match, document_match and hit separately. A spoken response without
a report is no_report, even if the transcript is correct. A transport failure
is not a model miss. after_prompt_ms is measured from the end of the scheduled
utterance or the text request to the tool call, not first-token latency.

See the [scenario guide](https://platform.moss.cn/docs/scenarios/moss-live/)
and [WebSocket reference](https://platform.moss.cn/docs/reference/moss-live/).

## Experimental desktop bridge (macOS)

Unlike the synthetic probe, this optional script runs the actual DeskDive
controller. It sends instructions, desktop images, tool results and, in voice
mode, microphone audio to MOSS Live 1.1. Desktop actions are possible. Use a
test desktop and the private key file described above. The bridge requires
the file even if MOSS_API_KEY is set. The normal DeskDive install is unchanged.

Build with the default Cargo target directory. Use Python 3.11+ and install
FFmpeg with libvpx on PATH. Run the offline retry tests before trying either
interactive command.

```sh
cargo build --release --locked --bin deskdive
uv run --no-project --with 'websockets>=15,<17' python scripts/test_moss_live_bridge.py
uv run --no-project --with 'websockets>=15,<17' python scripts/moss_live_bridge.py run --text-only
uv run --no-project --with 'websockets>=15,<17' python scripts/moss_live_bridge.py run
```

The bridge uses DeskDive's Gemini Live wire format on authenticated loopback
and connects upstream to MOSS via WSS. Frames follow DeskDive observations.
There is no independent continuous screen recorder. The temporary configuration
uses direct tool calls and OS verification. Existing takeover and confirmation
rules still apply. Type when idle and press Return. During active control a
physical key can pause the session before the terminal submits the line.
Use `/resume` after a pause. Prefer `--text-only` for keyboard-driven sessions.

Failed upgrades with HTTP 429, 502, 503 or 504, connection errors and timeouts
get up to three retries after 2, 4 and 8 seconds. A longer Retry-After takes
precedence up to 20 seconds. A longer server delay stops retries. Closing
the local connection cancels backoff. Established sessions and tool calls
are never replayed by the bridge.

### Live video with typed commands

After rebuilding the native executable, start the bridge with both flags.

```sh
uv run --no-project --with 'websockets>=15,<17' python scripts/moss_live_bridge.py run --text-only --live-video
```

With the MOSS launcher installed, use `deskdive run --text-only --live-video`.
The bridge requires a standalone session. It sends the initial screenshot
with the prompt, then streams VP8 over WSS during active model turns. Capture
targets five frames per second. The controller skips ticks during desktop
work, confirmation, or outstanding frame delivery. It stops sampling when
idle or paused. Typing while running still triggers physical takeover.

There is no microphone capture or local sound playback. The bridge generates
zero-valued PCM to keep the 16 kHz media clock advancing and ignores returned
audio. It displays the model's transcript. A spoken or written promise to act
does not establish that the model called a tool. Use DESKDIVE_MOSS_TRACE=1
to inspect video timestamps and event names during a test.
