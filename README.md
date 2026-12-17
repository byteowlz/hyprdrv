# hyprdrv

A Mac desktop assistant written in Rust with a Rune overlay. Bring it up
over the app you’re using. **Hold Space**, say what you want, then release.
You can also type a goal and press **Return**. Review the
next step and click **Run**. Use **Esc** to stop.

## Start

Use a Metal-capable Mac, Rust (tested with 1.97), Git and macOS Command Line
Tools. The first build fetches the pinned Rune revision and crates.

```sh
git clone https://github.com/byteowlz/hyprdrv.git
cd hyprdrv
cargo run --locked
```

With Just, `just app` builds an ad-hoc signed local application at
`target/hyprdrv.app`. Open it from Finder. Use **Control + Option + Space**
to hide or show the overlay. **Command + Q** quits while it has focus.
The microphone stays off until you choose to record. If an app takes
focus during a step, click the overlay to resume. The first click returns
focus. The shortcut can still cancel a task from another app.

## Ask for a result

* **What’s today’s schedule?** Review the proposed calendar. **Tab** changes
  sources when both are available. **Run** opens the day and requests times
  and titles. In voice and typed mode, results stay in the overlay and are
  never sent to the planner. Pi mode has a separate sharing prompt.
* **Bring Safari forward.** The app requests activation and checks which
  application actually came to the front.
* **Next tab**, **zoom in** or **scroll down** request native navigation.
  hyprdrv checks that the same control and window still exist before acting.
  When it cannot confirm a change, it stops.
* **Find Export** outlines a matching control. It does not activate it.

Outlook for Mac needs Automation permission. It reads the default account’s
default calendar. Its scripting interface can omit recurring meetings, so
check the opened calendar. An empty Outlook result is inconclusive. The
Google option opens the day in your default browser. A configured
`gog` installation can read the primary Google calendar. Its account can
differ from the browser login. Without that integration the browser opens
and the assistant reports that it couldn’t read events. Choosing a calendar
does not authorize trying another account.

For window inspection and navigation, allow the app or launching terminal
under **System Settings → Privacy & Security → Accessibility**, then restart
if needed. Some apps lack usable native controls. Scans are bounded to 2,048
nodes and 256 controls. The app uses Accessibility labels and frames. It
doesn’t stream screenshots, capture editable field values, or automate by
guessing mouse coordinates.

## Use the Mac from Pi

With the Pi coding agent installed on the same Mac, run `just install-pi`
from this checkout. Start Pi or enter `/reload` in an existing session.
Try “Use hyprdrv to check today’s schedule” or “Use hyprdrv to open Safari
and find the sidebar button.” Check the **Pi** request on your Mac. Click
the panel if it needs focus, then **Run** to approve that one step. **Esc**
or **Cancel** declines. A review expires after 30 seconds.

The extension registers one sequential tool named `hyprdrv`. Pi chooses
the steps. The Rust helper skips EAVS and speech and never registers the
voice shortcut. It starts on demand and keeps a private stdio pipe for the
Pi session. No network listener or desktop daemon is required.

| Tool arguments | Result |
| --- | --- |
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
data. The tool has no approval operation, free-form typing, arbitrary
URLs, shell commands or coordinate clicks. Other Pi tools retain their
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
one at a time. Every effect still requires a separate **Run** click.

### Other local clients

Launch `hyprdrv agent` and keep stdin open.
Send the same tool arguments as one UTF-8 JSON object per line, adding a
strictly increasing positive integer `id`. Wait for the matching
`{"id":1,"ok":true,"result":{…}}` or `{"id":1,"ok":false,"error":"…"}`
before sending the next request. Malformed input, duplicate IDs and
lines over 4 KiB close the session. Closing the pipe cancels pending review.

## Decisions and planning

Common requests resolve locally. For other goals, an optional [EAVS](https://github.com/byteowlz/eavs)
route can ask a decision model to choose a single action, refuse, or hand
the task to a planner. The decision model sees up to five relevant actions
plus the two routing choices. The planner retains the full tool catalog.
A score of 0.85 is a provisional routing threshold, never permission to act.

### Configure EAVS

Click the gear in the command bar or press **Command + ,** while idle.

1. Open **Connection**. It opens automatically on first use. Enter your
   HTTPS gateway origin without a path, or leave it empty for local EAVS.
   Paste a scoped virtual key and click **Done**.
2. Choose **Fetch models** to read the key-filtered catalog without sending
   a goal. Open **Planner** or **Decision** and search by model or provider.
   Use the arrow keys to browse and **Return** to choose.
3. Pick a chat planner and optionally a System One decision model. Use **Off**
   to disable the decision model. Saved routes stay selectable when the
   gateway omits them. **Enter manually** takes a provider and a model ID.
4. To check the draft, open **Connection** and click **Test connection**.
   This sends a fixed question to the selected models and reports latency.
   Click **Done** to return. **Save** or **Command + S** on the main settings
   sheet applies the changes to the next goal.

Use **Esc** or the back arrow to leave a picker or undo edits on a subpage.
The close button discards the whole draft. A submitted request can still finish.

Settings writes a private, user-only TOML file at
`$XDG_CONFIG_HOME/hyprdrv/eavs.toml` (defaults to
`~/.config/hyprdrv/eavs.toml`). The key is stored as plaintext in that file.
The editor hides saved keys. Leave the key field blank to keep the current
key, or enter a new one when changing gateways. Saving can reformat the file
and remove comments. You can also configure it by hand.

```toml
base_url = "https://eavs.example.org"
provider = "my-planner"
model = "my-chat-model"
key = "YOUR_SCOPED_VIRTUAL_KEY"

[decision]
provider = "my-decider"
model = "vllm-sr/d3-lite"
```

When `base_url` is set, hyprdrv uses verified HTTPS and the virtual key alone.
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

Without EAVS, a locally installed `~/.cargo/bin/dcsnmkr` can suggest single
actions for eligible requests using an already cached D3 Lite checkpoint.
Cold CPU launches can be slow. The general planner requires EAVS.

The planner can request the current window’s control labels, point to a
control, propose a supported native navigation button or action, ask a
question, or return an answer. Sharing labels requires review. Optional
`HYPRDRV_VQTRS_PORT` orders labels via a trusted local vqtrs reranker with a
120 ms deadline. It receives the goal and control labels. The planner gets
bounded context with original indices. A button proposal must reference a
pressable index from that exact observation. Every new action requires a
fresh click on **Run**. A pending review expires in 30 seconds.

A goal is bounded to six steps. Cancellation prevents later steps and
discards pending replies. It can’t recall an already submitted request or
undo a dispatched action. The app has no general shell, arbitrary typing,
payment, or message-sending tool. Use `HYPRDRV_TIMING=1` for phase times
without request content.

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
overlay. **Run** remains a separate physical gesture for each action.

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
