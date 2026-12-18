# hyprdrv

Give your Mac a goal in a Rune overlay. **Hold Space**, say what you
want and release, or type the goal and press **Return**. Local shortcuts
run directly. For a general task, review the goal once. hyprdrv uses the
[Cua Rust SDK](https://github.com/trycua/cua/tree/main/libs/cua-driver/rust)
in-process to read windows, send input to a particular window and check
what changed. Your chosen planner decides the next step from fresh evidence.

## Start

Use a Metal-capable Mac, Rust (tested with 1.97), Git and macOS Command Line
Tools. The first build fetches the pinned Rune and Cua revisions and crates.

```sh
git clone https://github.com/byteowlz/hyprdrv.git
cd hyprdrv
cargo run --locked
```

With Just, `just app` builds an ad-hoc signed local application at
`target/hyprdrv.app`. Open it from Finder. Use **Control + Option + Space**
to show the overlay or **stop a running task** from another app. **Esc**
cancels while the bar has focus. **Command + Q** quits while focused.
Click the overlay to refocus it if an app activation interrupts a review.

While a goal is running, focus the bar and **hold Space** or click **Mic**
to replace it by voice. Start typing or paste to replace it with text.
**Command + E** stops the task and brings its goal back for editing.
Starting a correction cancels the old goal immediately, even if you
discard the correction. A new goal gets its own review. A request already
sent to a provider may finish, but its reply cannot drive the new goal.

1. In macOS **System Settings → Privacy & Security → Accessibility**, allow
   the app or terminal you run. Relaunch it after granting access. For
   optional screenshots, allow Screen Recording as well.
2. In hyprdrv press **Command + ,**, [choose a provider](#configure-providers) and
   select an available chat planner. A decision model alone cannot plan a
   multi-step goal. Choose an image-capable planner for visual work.
3. Try a read-only goal on a document you can share with your planner,
   such as “Summarize the visible section of the document in TextEdit.”
   Click **Run** on the goal. The bar shows progress and **Stop**.

`cargo run --locked -- check-desktop` checks the embedded driver and the
caller's Mac permissions without reading a window. An installed app and
a process launched from a terminal may have different permissions.
`cargo run --locked -- check-models` tests the selected model routes
without desktop data and reports scoped candidates on failure.

To measure a real app switch on an unlocked Mac, run
`cargo run --locked -- bench-start` with another app in front.
It **opens Calculator** and reports the first status separately from
confirmed foreground activation. The switch time is empty if Calculator
was already in front. `cargo run --locked -- bench-start --schedule`
times local routing and calendar selection only. It opens no apps and
reads no appointments.

## Ask for a result

* **What’s today’s schedule?** uses the preferred available calendar.
  hyprdrv favors Outlook when installed, except when a supported browser
  is in front and Google access via `gog` is available. If no direct Google
  reader is installed, it opens the day in the browser. With a planner
  configured it can then request desktop access to inspect that page.
* **Bring Safari forward** requests activation and checks the front app.
* **Find yesterday’s invoice in Mail and tell me the total** goes to the
  general planner. Success depends on what the app exposes, whether the
  invoice is accessible and the selected model. A screenshot may be
  needed to read the visible part of an attachment.
* **Highlight Export** only outlines a matching control. The separate
  keyboard guide also stays read-only.

Outlook needs Automation permission and reads the default calendar on the
default account. Recurring meetings can be missing. An empty Outlook
result is inconclusive. The `gog` account can differ from the browser login.
Direct calendar results stay in the overlay for typed and spoken goals.
For a desktop goal, text in an observed calendar window can reach the selected provider.

## What Run allows

Run approves one desktop goal for up to 32 steps and five minutes.
The planner gets open app names and bounded text from selected windows,
including readable field values, document content and control labels. The
first app is covered by the goal review. Additional apps and the first
screenshot of each window prompt separately. Once approved, visual mode
can refresh that window’s image on subsequent steps and monitor small
previews of that window locally for motion. The model provider can
receive and log the requested screenshots and text. Use trusted providers and close
unrelated sensitive content.

The driver targets one process and window at a time. It can launch apps
by name, click live controls, type into focused editable fields, send
supported keys and scroll. Pixel clicks and drags use a fresh matching
window image. Input is checked again before dispatch. The planner sees
the updated state when it next plans. An unresolved effect stops further input
unless a fresh observation shows a change. A change alone cannot establish
that the model interpreted the result correctly.

Routine navigation and literal text from the goal can run without further
clicks. hyprdrv asks again for unfamiliar buttons, recognized consequential
actions such as Send or Delete, generated text, unlabelled clicks and
drags. This classification depends on app-provided labels and roles and
can make mistakes. Known sensitive windows and detected password fields
are blocked. Use supervision for important tasks. Some apps lack usable
Accessibility data or reject targeted background input. There is no
fallback to global mouse or keyboard control.

### Fast navigation

Type “Open Inbox → Invoices. What arrived today?” or say “In this
window, open Inbox, then Invoices.” After goal approval, hyprdrv can
follow two to five explicit labels immediately. It needs a unique
literal match at every step and returns to the planner on a miss.
Starting with “In this window” also lets it read the active window
before the first planning call.

For other requests the planner can supply up to five names at once.
Each step reads the active window again. A unique matching label,
including a numbered heading, needs no model call. For a partial match
the configured decision model can see the target name and up to three
related control labels. It can pick one
or abstain. A missing decision model, incomplete control list, duplicate
match or weak score sends the task back to the planner.

### Optional local Kinglet navigation

On Apple silicon, [Kinglet](https://huggingface.co/sahilmahendrakar/Kinglet-2B)
can pick a navigation control without a chat round trip. Install
[uv](https://docs.astral.sh/uv/) and Git first. The first command downloads several
GB including the pinned [OpenDive](https://github.com/sahilmahendrakar/opendive)
model code, MiniLM gate, [Liquid d1-2B](https://huggingface.co/LiquidAI/d1-2B)
and action adapter. Review the [model license](https://huggingface.co/sahilmahendrakar/Kinglet-2B/blob/main/LICENSE)
before use. The models are separate from hyprdrv's MIT license.

```sh
just install-kinglet
just check-kinglet
just talk-kinglet
```

The check uses real local models with simulated controls. Talk runs the
models offline on a private loopback port until you quit. To try it,
bring a window with named links or tabs to the front and type or say
“In this window, open my personal invoices.” Change the name to match
your window. Review the goal once. This form can work without a configured
planner. It reports success only after a new matching title or selection.
With a planner configured, a miss or an unsupported goal can send current
evidence to that provider under the normal goal review.

The 23M CPU gate ranks up to 256 routine controls. It sees the target,
app name and control labels from a completed goal. It caches the latest
candidate embeddings in memory for up to five idle seconds. The 2B Metal
model picks from up to 16 labels in screen order. Unique literal matches skip both models. A model-selected click needs a
unique eligible label, a matching term, a score of at least 0.85 and a
fresh window check. If the shortlist omits a plausible match, the shortcut
stops. Wait, handoff and low scores produce no selection. Both models
can make mistakes. They receive no screenshots, keystroke permissions
or provider credentials in requests. They cannot approve a review.

To use the gate with dcsnmkr instead, start D3.1 as described below,
then run the following in the same shell as `HYPRDRV_D31_PORT`.

```sh
uv run --python 3.12 scripts/kinglet/gate.py install
just build
uv run --offline --python 3.12 scripts/kinglet/gate.py launch -- target/debug/hyprdrv talk
```

For a standalone gate use `service run --port 18770` instead of `launch`
and set `HYPRDRV_KINGLET_PORT=18770` in the client. Set
`HYPRDRV_KINGLET_ACTION=1` only with a server started with `--action`.
Gate-only mode can use the configured decision provider when the local
D3.1 service is absent. External decisions still receive at most three
related names. Only use trusted local services.

### Streaming planner actions

Talk and Pi request streamed chat completions by default. For "In the
frontmost window, open Inbox, then Invoices", the planner can send two
to five exact names from the goal. hyprdrv can start after the first
complete name and its following comma. Each click needs a unique routine
control in the current window. The next one uses a fresh Accessibility
read and a confirmed destination.

For "In this window, find the phrase blue sky", hyprdrv can press Cmd+F
while the planner finishes the query. Typing requires the literal phrase
in your goal and a newly focused editable search field in the same window.
This sequence never presses Return. Normal review rules still apply.

The final command and ordinary single steps wait for the full reply.
Cancelling or losing the stream discards remaining commands. An earlier
click or Cmd+F may already have happened. Check the window before retrying.
A provider that returns regular JSON gets one request and no early dispatch.
For providers that reject streaming, start with
`HYPRDRV_PLANNER_STREAM=0 just talk`. Set `HYPRDRV_TIMING=1` to compare
`planner_record` and `planner_done` timings without recording request text.

For a compatible model, try `HYPRDRV_PLANNER_REASONING=none just talk`
to request `reasoning_effort: "none"` for the session. This can shorten
the wait for the first command and can reduce accuracy on harder goals.
Leave it unset for the provider default. Unsupported providers may
reject the request.

The driver listens for Accessibility changes while checking the result
of each input. A notification can trigger an earlier read. Timed checks
still work if the app sends no notification. The next click requires a
new matching title or selection in the same active window. This path
uses Accessibility alone and cannot approve a consequential action.

While the planner works, the desktop worker watches the same window and
checks again when the reply arrives. It refreshes screenshots only for
a window already in visual mode. A changed window invalidates the reply.
After two consecutive retries the task stops if the window keeps changing.

### Waiting for visual changes

After you approve screenshots for a window and Cua successfully reads it,
hyprdrv can start a local ScreenCaptureKit stream for that window. It
keeps one 64×36 brightness preview in memory. It captures no audio, sends
no previews to the planner and stops on a window handoff, exit from
visual mode, cancellation or goal completion. If the stream is unavailable,
hyprdrv keeps using Accessibility notifications and timed window checks.
The signed app bundle is recommended on macOS versions that require
direct capture consent.

A visual action or wait can trigger a fresh read as soon as the picture
settles. A second steady frame or 35 ms with no further motion ends the
wait. Continuous animation gets a 120 ms settling budget from the first
detected change. This excludes the time to read the window and run the
model. A small high-contrast change can also wake a read. During inference,
settled motion can trigger an earlier check of a pending reply. The preview
only controls timing. Cua still verifies the actual window, controls and
full image before pixel input.

Run `just check-motion` to time simulated transitions without accessing
your desktop. For real goals, `HYPRDRV_TIMING=1` prints timing events
including `preview_started`, `preview_unavailable`, `preview_settled`
and `preview_poll` without recording window content.

After an input without a confirmed navigation target, the optional
decision model can check progress in parallel with the planner. It sees
the goal, action type, whether the window changed, before and after titles
and a few navigation labels. Its advice can prompt a wait or a fresh plan
when the outcome looks unclear, off course or already complete. Late and
low-confidence replies are ignored. Advice cannot verify success, approve
an action or send input. These are separate provider requests.

## Use the Mac from Pi

With Pi on the same Mac, run `just install-pi` and start Pi or enter
`/reload`. Ask Pi to delegate a complete task to hyprdrv. Review the
**Pi** goal in the overlay. After approval, the same Rust loop handles
the task through hyprdrv’s configured planner. Pi receives the final
text, which can include a question or partial result. Cancel from Pi
while the helper is active. The extension times out after six minutes.

Individual inspect, act and press operations still require their own
review. Those operations skip the planner. The helper starts on demand with
a private stdio pipe, no listener, microphone or global shortcut.

| Tool arguments | Result |
| --- | --- |
| `{"op":"goal","goal":"Find invoices in Mail and summarize the latest one"}` | Approve the goal once. Receive an untrusted text result after the routine steps. |
| `{"op":"catalog"}` | List the exact action IDs without opening a window or reading the desktop. |
| `{"op":"act","action":"schedule.today"}` | Review the calendar source and share today's times and event titles with Pi. A browser-only result explicitly says no events were read. |
| `{"op":"act","action":"open.safari"}` | Check that the requested app reached the foreground. Other action IDs cover native navigation and fixed destinations. |
| `{"op":"inspect","query":"sidebar","limit":5}` | Review sharing the foreground app name, matching control labels and window-relative bounds in points. Query and limit are optional. The default is 24 controls, maximum 40. |
| `{"op":"press","ref":"…"}` | Request one eligible native toolbar button by its exact returned reference. Review the highlighted target before Run. |

Only rows with a `ref` can be pressed. References expire after 60 seconds
and the next inspection or action invalidates the whole set. The helper
checks the original window and native button again after review. Receipts
distinguish a verified foreground app, a visible control change and an
unverified launch request. A failed verification may follow an action
that already ran. Do not retry it automatically.

Approved results enter the Pi conversation and can reach its model
provider and session logs. Treat labels and event titles as untrusted
data. Pi cannot supply an approval, raw input event or shell command through
this tool. Other Pi tools retain their
own permissions. Cancelling Pi cannot undo an action already sent.

The installer copies the extension to
`$PI_CODING_AGENT_DIR/extensions/hyprdrv/index.ts` (default agent directory
`~/.pi/agent`) and a separately signed helper to
`~/.local/lib/hyprdrv/hyprdrv.app`. Run the same recipe to update both.
To try it for one session without installing, use the following before
installing the global extension.

```sh
just build
HYPRDRV_BIN="$PWD/target/debug/hyprdrv" pi -e "$PWD/pi/index.ts"
```

### Decision models in Pi

For a known action, let Pi call `hyprdrv` directly. For ambiguous routing,
start Pi with `pi --tools +codemode`. Pi owns the classifier connection,
usage and credentials. This extension never imports your hyprdrv key
into Pi. With the optional Pi EAVS provider, use `/eavs-refresh`, then list
the scoped classifier IDs in Code Mode.

```js
return (await models.getAvailableOfType("classifier", "eavs")).map(m => m.id)
```

An empty list means no classifier was discovered for this Pi session.
Check the gateway's classifier catalog and the scope of Pi's key.
For a configured classifier, replace `provider/model` below with its exact
ID. This example asks for a suggestion without opening an app.

```js
const { actions } = JSON.parse(await tools.hyprdrv({ op: "catalog" }))
const model = await models.getModelOfType("classifier", "eavs", "provider/model")
if (!model) return "No classifier"
const ids = ["open.calendar", "schedule.today"]
const candidates = actions.filter(a => ids.includes(a.id))
const criteria = Object.fromEntries(candidates.map(a => [a.id, a.label]))
criteria.abstain = "Neither matches or the request is unclear"
const result = await models.classify(model, {
  state: { request: "What is on my schedule today?" },
  questions: { action: { type: "choice", instructions: "Choose the best match.", criteria } }
})
const id = result.answers?.action?.choice
return result.stopReason === "stop" && ids.includes(id) ? id : "abstain"
```

Use the smallest relevant state. A classifier can receive the data in
`state` through a different provider from the chat model. Keep private
observations out of it unless explicitly authorized. Run desktop requests
one at a time. Use `goal` for one complete task.

### Other local clients

Launch `hyprdrv agent` and keep stdin open.
Send the same tool arguments as one UTF-8 JSON object per line, adding a
strictly increasing positive integer `id`. Wait for the matching
`{"id":1,"ok":true,"result":{…}}` or `{"id":1,"ok":false,"error":"…"}`
before sending the next request. Malformed input, duplicate IDs and
lines over 4 KiB close the session. Closing the pipe cancels pending review and stops later steps.

## Decisions and planning

Exact shortcuts avoid inference. Short single-action requests can go to
an optional decision model through [EAVS](https://github.com/byteowlz/eavs).
It chooses from up to five relevant shortcuts, refusal or planning.
The provisional routing threshold is 0.85. More complex goals bypass
this shortcut ballot. The planner receives a fresh choice of windows,
recent action receipts and the latest observation. Window text and images
are treated as untrusted data.

### Configure providers

Click the gear or press **Command + ,** in the empty bar. The first time,
hyprdrv opens **Providers**. With a saved connection, **Command + L**
jumps straight to the planner picker.

1. Choose **Provider** to switch, edit the selected connection or add one.
   Each connection remembers its own key and model choices.
   * For **EAVS gateway**, pick a detected gateway or enter an HTTPS origin
     without a path. Leave the URL empty for local EAVS. Paste a scoped
     virtual key.
   * For **OpenAI compatible**, enter the API base URL and its own API key.
     A bare origin uses `/v1`. A path such as `/api/v1` is used as entered.
     Only literal loopback addresses such as `http://127.0.0.1:8080`
     and `http://[::1]:8080` allow HTTP or an empty key.
2. Click **Next** or open **Planner**. The picker fetches the catalog in
   the background. Type to filter, then use the arrow keys and **Return**
   or click a model. Refresh to reload. **Not listed** means a saved ID is
   absent from the current catalog. If the server cannot list models, use
   **Enter manually**.
3. For EAVS, **Decision** can also select a System One classifier or **Off**.
   A key that only lists decision models needs access to a chat planner
   for general goals. Direct connections use a single chat model.
4. **Test connection** sends a fixed question and shows model latency.
   It sends no desktop data. **Save** or **Command + S** applies the
   changes to the next goal. To remove an inactive connection and its key,
   click its ×, confirm removal and save.

**Esc** goes back. Closing the sheet discards all unsaved edits. A request
already submitted to a provider may still finish.

EAVS detection checks for local configuration, an HTTPS `EAVS_URL` and
compatible HTTPS connections enrolled with `eavs device`. It never scans
the network, probes detected hosts or imports keys. For a gateway on
another Mac, enter its HTTPS origin once if it isn't listed. The picker
uses the selected gateway’s key-filtered `/v1/eavs/catalog`. It does not
enumerate that gateway’s peers. A direct server must support Chat Completions
(`POST /chat/completions` relative to the API base). Its `GET /models` list
may include models that cannot chat. Test the selected model before use.

Settings writes a user-only file at `$XDG_CONFIG_HOME/hyprdrv/eavs.toml`
(default `~/.config/hyprdrv/eavs.toml`). **Keys are plaintext in that file.**
The editor hides stored keys. Leave the key field blank to keep the key
for the same destination. Changing destinations requires a new key unless
the new connection allows keyless access. The active connection sits at the
document root. Other connections use `[[saved_providers]]`. Saving can
reformat the file and remove comments. Existing EAVS files still work.

```toml
base_url = "https://eavs.example.org"
provider = "my-planner"
model = "my-chat-model"
key = "YOUR_SCOPED_VIRTUAL_KEY"

[decision]
provider = "my-decider"
model = "vllm-sr/d3-lite"
```

For EAVS with `base_url` set, hyprdrv uses verified HTTPS and the virtual key alone.
The client needs no local EAVS service or listener token. Omit `base_url` for
loopback. In that case the port and listener token come from
`eavs/config.toml` in the same config root. `EAVS_AUTH_TOKEN` overrides the
local listener token. The client disables proxies and redirects. EAVS may log
or forward requests. Check provider and logging settings before submitting
private goals.

```sh
cargo run --locked -- check-models
```

This sends a fixed scheduling question to each configured model and shows
latency and the proposed step. It never opens a calendar or runs the proposal.

Without a configured provider, a locally installed `~/.cargo/bin/dcsnmkr` can suggest single
actions for eligible requests using an already cached D3 Lite checkpoint.
Cold CPU launches can be slow. General goals require a chat planner.

To use a local decision model for navigation and progress checks, use a
service-capable build of dcsnmkr with a cached D3.1 Nano checkpoint.
Start it in one terminal and open hyprdrv in another.

```sh
dcsnmkr service run --engine d3 --checkpoint d3.1-nano --backend cpu \
  --speed-profile fast --offline --host 127.0.0.1 --port 18631
```

```sh
export HYPRDRV_D31_PORT=18631
cargo run --locked -- check-models
cargo run --locked -- talk
```

Use a trusted loopback service. This experimental CPU text route receives
the navigation and progress details above at `/v1/systemone` without
provider keys.
It has a 1.5 second deadline. The connection test adds a fixed “Today”
control check. Unset `HYPRDRV_D31_PORT` and restart to use the saved
decision settings for both checks. The initial shortcut decision and chat
planner always use the existing configuration.

Optional `HYPRDRV_VQTRS_PORT` sends the goal and control labels to the
local vqtrs reranker with a 120 ms deadline. Its ranking is a hint.
A pending review expires after 30 seconds. Cancellation prevents later
steps and discards pending replies. It can’t recall an already submitted
request or undo a dispatched action. Use `HYPRDRV_TIMING=1` for phase
times without request content.

## Voice

Use a trusted local eaRS server with `dictation-drain/1` on
`127.0.0.1:8765`. For an installed and configured server, start it separately
with `ears server start --bind 127.0.0.1:8765`. Use `just speech-check` to
test negotiation without opening the microphone.

Hold **Space** with an empty input or click **Mic**. Grant macOS microphone
permission on first use and start again. Speak when **Listening** appears.
Release Space or click **Finish** to submit the final text. Hitting the 25-second
limit discards the command.
**Esc** or switching away cancels and clears speech. The app streams mono
audio to the local server. It saves neither audio nor transcripts. Check the
server’s logging and listener settings separately.

hyprdrv doesn’t identify speakers. Anyone audible while the microphone
is active can influence the request. Only the completed, acknowledged
transcript goes through the same command router as typed goals. This may
send the text to configured model providers. Partial text stays in the
overlay. A completed voice command can run a shortcut immediately.

### Faster English voice input

On a Mac with a Moonshine-enabled `ears-server` on PATH and a local **Tiny
Streaming English** model bundle, quit any running hyprdrv and run

```sh
just talk-fast /path/to/tiny-streaming-en
```

Hold Space as usual. The launcher checks its own loopback listener on
port 18767, keeps the model warm until hyprdrv exits and leaves your
usual dictation server alone. It uses isolated server state and requests
no downloads. The model path defaults to `HYPRDRV_MOONSHINE_MODEL`, then
`../moonshine/test-assets/tiny-streaming-en`. Use a trusted directory.
This small English model can add or miss words, especially at abrupt
endings. Try your own phrases before relying on it for desktop commands.
Use `just talk` for the regular server and other languages.

`HYPRDRV_EARS_PORT` selects a local port (1–65535). Audio always goes to
127.0.0.1. `HYPRDRV_EARS_PAD_MS` appends 0–240 ms of digital silence in a
burst before the final drain. The regular default is 0, the Moonshine
launcher uses 120. No microphone audio after release is included.
The app still waits for the final transcript and matching acknowledgement.

### Optional Earlybird voice input

An eaRS build with the `earlybird`
feature and its `scripts/setup-earlybird.sh` installer can run
[Earlybird 29M](https://huggingface.co/sahilmahendrakar/Earlybird-29M)
on CPU. It predicts English words early and can add or miss words.
This requires a development build of eaRS. Check for the installer in
your checkout first. Use the normal voice path for other languages.

```sh
root="$HOME/.local/share/ears/earlybird-29m"
(cd ../eaRS && bash scripts/setup-earlybird.sh "$root" && cargo build --locked --release --no-default-features --features earlybird --bin ears-server)
export HYPRDRV_EARS_BIN="$PWD/../eaRS/target/release/ears-server"
just talk-earlybird "$root"
```

The installer needs a new directory. On subsequent runs reuse the same
directory and server binary. The launcher defaults to zero extra padding.
Only the final transcript with its matching drain acknowledgement is used
for a goal. To combine with Kinglet, run `just install-kinglet` once, then
start both in the same session with the following command.

```sh
bash scripts/voice-fast.sh --earlybird "$root" just talk-kinglet
```

### Measure recognition without running a goal

```sh
just build
target/debug/hyprdrv bench-voice command.wav
bash scripts/voice-fast.sh /path/to/tiny-streaming-en target/debug/hyprdrv bench-voice command.wav --show-text
```

Use a 20 ms to under 25 s mono PCM16 WAV at 8–192 kHz, for example an
offline spqx recording. Replay runs at real speed through the same
resampler, packet queue, cutoff and eaRS protocol as Talk. Only complete
20 ms packets up to EOF are eligible. It never opens the mic, calls a
planner or submits a goal. To include the transcript and any matching
local shortcut ID in JSON, add `--show-text`.

With Kinglet installed, `HYPRDRV_CONTROL_REPLAY_WAV=/path/to/command.wav just check-kinglet`
also feeds the confirmed transcript into a simulated navigation test.
Use the exact spoken request “In this window, open my personal invoices.”
It needs a running eaRS server. It never clicks your desktop.

Compare `release_to_ack_ms` across identical clips on warm servers.
`first_preview_ms` starts with playback and can be null.
`release_to_tail_ms`, `release_to_final_ms` and `release_to_ack_ms`
start at simulated release. The last includes sending queued audio,
decoding and the ordered acknowledgement. Model startup, microphone
hardware, UI scheduling and action execution are outside this interval.
Count failed or empty transcripts as misses when comparing accuracy.

## Keyboard guide

Run `just guide` separately with the assistant closed. Focus the window you
want to search and press **Control + Option + Space**. Type a control name.
Tab advances and Shift + Tab goes back. Click the control yourself or press
Esc to dismiss. The standalone guide never records or activates controls.

## Development

```sh
cargo check --workspace
just check-all
just speech-check
just native-check
```

Unit tests exercise input, routing, cancellation and authorization without
accessing your desktop, microphone or accounts. The last two checks verify
eaRS negotiation and shortcut registration. They do not prove live
microphone capture, calendar access or desktop control.

`just test-pi` runs offline with Node and the installed Pi SDK (tested with
Pi 1.10). It exercises a scripted model turn, Code Mode with a synthetic
classifier, native discovery, rejected requests and transport failures
without opening the desktop. Set
`PI_SDK_DIR` to the Pi coding agent package directory if the `pi` executable
on PATH is a wrapper.

To render the command bar and settings offscreen with synthetic data, run
the following from the repository root on a Mac with Metal.

```sh
mkdir -p target/renders
HYPRDRV_RENDER_DIR="$PWD/target/renders" cargo test --locked --lib talk:: -- --ignored --test-threads=1
```

The application code uses the [MIT license](LICENSE). The embedded Google
Material Symbols Sharp vectors use the [Apache 2.0 license](src/material-symbols-Apache-2.0.txt).
