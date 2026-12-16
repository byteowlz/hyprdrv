# hyprdrv

Find a control in the Mac app you’re using. Press **Control + Option + Space**,
type part of its name and follow the green outline. You choose where to click.

![The sample audio editor with Export highlighted](assets/guide.png)

## Try the sample

Build with Git, Rust (tested with 1.97), macOS Command Line Tools and a
Metal-capable Mac. Cargo fetches the pinned Rune revision and crates on the
first build. No API key, model or account is needed.

```sh
git clone https://github.com/byteowlz/hyprdrv.git
cd hyprdrv
cargo run --locked -- demo
```

The sample window uses synthetic controls. Type `edit` to highlight Trim and
Split, then press Tab to switch between them. Escape clears the sample query.
This mode works without Accessibility access.

## Search a real window

```sh
cargo run --locked -- guide --check
cargo run --locked -- guide
```

The first command checks shortcut registration and reports the current
Accessibility permission. The second runs in the foreground until you quit.
It waits for the shortcut before looking up the frontmost app.

1. For live search, allow the launching terminal or executable in **System
   Settings → Privacy & Security → Accessibility**. Restart it if needed.
2. Focus the window you want to search. Press **Control + Option + Space**.
   Wait for the Find bar before typing.
3. Type a control name. Tab or Down advances, Shift+Tab or Up goes back.
   The strongest outline marks the current match. Up to six appear at a time.
4. Click the control yourself or press Escape to dismiss. Enter has no action.
   Press Ctrl-C in the launching terminal to quit the host.

For a conflicting shortcut, try `cargo run --locked -- guide --hotkey ctrl+shift+g`.

## What it reads

During a search, a worker inspects the focused window’s Accessibility tree.
It looks for enabled controls such as buttons, checkboxes and links, reads
their titles, descriptions and positions, and skips editable text subtrees.
Control labels can contain private information. Search stays in memory.
The guide does not collect screenshots, clipboard contents or audio, save
queries, call a model, or inject clicks or keystrokes.

The guide checks window identity and bounds during refresh. It dismisses on
focus loss, window movement, stale results or 30 seconds of inactivity.
Controls can move between scans. Verify the target before clicking.

## Early development limits

The live adapter is macOS-only. Some applications omit accessible labels or
use custom controls. A scan visits up to 2,048 nodes and returns up to 256
controls. Large or slow windows may time out. The guide uses the display
containing the largest part of the window. Restart after changing displays.
Overlapping windows can obscure targets.

Search, dismissal and geometry have synthetic tests. The sample render and
native shortcut check do not verify live Accessibility results in other apps.

## Development

```sh
just check-all
cargo run --locked -- demo --scene edit --snap /tmp/hyprdrv.png
```

The demo also supports `blank`, `missing` and `denied` scenes for offscreen
renders. The renderer needs a Metal device even without a visible window.

[MIT license](LICENSE)
