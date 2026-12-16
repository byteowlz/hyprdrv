//! A read-only desktop guide with separate sample and live entry points.
mod fixture;
#[cfg(target_os = "macos")]
mod live;
#[cfg(target_os = "macos")]
mod macos;
pub mod model;
mod view;

use model::Services;

const HELP: &str = "hyprdrv   Find controls in the focused window

  hyprdrv demo                      Try the interactive sample window
  hyprdrv demo --snap FILE          Render the sample offscreen
  hyprdrv guide                     Run the macOS guide (Ctrl+Option+Space)
  hyprdrv guide --hotkey CHORD      Use a different shortcut, e.g. ctrl+shift+g
  hyprdrv guide --check             Test registration and quit without reading any window

Type a control name. Tab and Shift+Tab cycle matches. Esc dismisses the guide.
The guide highlights controls and never activates them.";

pub fn run(services: Services) -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        None | Some("--help" | "-h") => {
            println!("{HELP}");
            Ok(())
        }
        Some("--version") => {
            println!("hyprdrv {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("demo") => {
            let args: Vec<_> = args.collect();
            for pair in args.chunks(2) {
                if pair.len() != 2
                    || !matches!(
                        pair[0].as_str(),
                        "--snap" | "--scene" | "--tree" | "--script" | "--at"
                    )
                {
                    return Err(
                        "demo accepts --snap, --scene, --tree, --script and --at with values"
                            .into(),
                    );
                }
            }
            view::demo(services.rank, args)
        }
        #[cfg(target_os = "macos")]
        Some("guide") => {
            let mut hotkey = "ctrl+alt+space".to_string();
            let mut check = false;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--hotkey" => hotkey = args.next().ok_or("missing hotkey")?,
                    "--check" => check = true,
                    _ => return Err("guide accepts --hotkey CHORD and --check".into()),
                }
            }
            live::run(services, &hotkey, check)
        }
        #[cfg(not(target_os = "macos"))]
        Some("guide") => Err("guide requires macOS".into()),
        _ => Err(HELP.into()),
    }
}
