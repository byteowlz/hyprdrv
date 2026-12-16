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
  and titles. Results stay in the overlay and are never sent to the planner.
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

To render the command bar and settings offscreen with synthetic data, run
the following from the repository root on a Mac with Metal.

```sh
mkdir -p target/renders
HYPRDRV_RENDER_DIR="$PWD/target/renders" cargo test --locked --lib talk:: -- --ignored --test-threads=1
```

The application code uses the [MIT license](LICENSE). The embedded Google
Material Symbols Sharp vectors use the [Apache 2.0 license](src/material-symbols-Apache-2.0.txt).
