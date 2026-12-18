//! A Rune desktop assistant with local speech and a read-only guide.
#[cfg(target_os = "macos")]
mod catalog;
#[cfg(target_os = "macos")]
mod commands;
#[cfg(target_os = "macos")]
mod cua;
#[cfg(target_os = "macos")]
mod decide;
#[cfg(target_os = "macos")]
mod discovery;
#[cfg(target_os = "macos")]
mod driver;
#[cfg(target_os = "macos")]
mod fast;
#[cfg(target_os = "macos")]
mod gateway;
#[cfg(target_os = "macos")]
mod goal;
#[cfg(target_os = "macos")]
mod kinglet;
#[cfg(target_os = "macos")]
mod navigation;
#[cfg(target_os = "macos")]
mod planner;
#[cfg(target_os = "macos")]
mod preferences;
#[cfg(target_os = "macos")]
mod retrieval;
#[cfg(target_os = "macos")]
mod schedule;
#[cfg(target_os = "macos")]
mod timing;

#[cfg(test)]
mod fixture;
#[cfg(target_os = "macos")]
mod live;
#[cfg(target_os = "macos")]
mod macos;
pub mod model;
#[cfg(target_os = "macos")]
mod talk;
mod view;
#[cfg(target_os = "macos")]
mod voice;

use model::Services;

const HELP: &str = "hyprdrv   Ask a desktop assistant

  hyprdrv [talk]                    Show the goal overlay (Ctrl+Option+Space)
  hyprdrv agent                     Serve a Pi session over stdin/stdout with native review
  hyprdrv check-desktop             Check Cua and Mac permissions without reading a window
  hyprdrv check-models              Test configured inference routes without taking action
  hyprdrv bench-voice WAV [--show-text]  Time eaRS on a file without submitting a goal
  hyprdrv bench-start               Open Calculator and time foreground activation
  hyprdrv bench-start --schedule    Time local routing only, without opening or reading a calendar
  hyprdrv talk --check              Check eaRS without opening the microphone
  hyprdrv guide                     Run the macOS guide (Ctrl+Option+Space)
  hyprdrv guide --hotkey CHORD      Use a different shortcut, e.g. ctrl+shift+g
  hyprdrv guide --check             Test registration and quit without reading any window

Cmd+, opens provider settings. Cmd+L opens the planner picker.
Type a goal and press Return. Shortcuts run immediately. Approve a desktop goal once.
Hold Space to give a command through eaRS. Release to submit. Esc cancels. Cmd+Q quits.
While a goal runs, hold Space or type to replace it. Cmd+E stops and edits the current goal.

In guide mode, type a control name. Tab and Shift+Tab cycle matches. Esc dismisses the guide.
The guide highlights controls and never activates them.";

pub fn run(services: Services) -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--help" | "-h") => {
            println!("{HELP}");
            Ok(())
        }
        Some("--version") => {
            println!("hyprdrv {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        #[cfg(target_os = "macos")]
        Some("agent") if args.next().is_none() => talk::run_agent(services),
        #[cfg(target_os = "macos")]
        Some("check-desktop") if args.next().is_none() => {
            let _driver = cua::Driver::new(Default::default())?;
            let permissions = cua_driver_sdk::current_mac_os_permission_status();
            println!(
                "Cua runtime ready. Accessibility = {}. Screen Recording = {}.",
                permissions.accessibility, permissions.screen_recording
            );
            if permissions.accessibility {
                Ok(())
            } else {
                Err("Allow Accessibility for the application you run.".to_string())
            }
        }
        #[cfg(target_os = "macos")]
        Some("check-models") if args.next().is_none() => gateway::check(),
        #[cfg(target_os = "macos")]
        Some("bench-voice") => {
            const USAGE: &str = "Usage: hyprdrv bench-voice WAV [--show-text]";
            let path = args.next().ok_or(USAGE)?;
            let show_text = match args.next().as_deref() {
                None => false,
                Some("--show-text") if args.next().is_none() => true,
                _ => return Err(USAGE.into()),
            };
            voice::bench::run(&path, show_text)
        }
        #[cfg(target_os = "macos")]
        Some("bench-start") => match args.next().as_deref() {
            None => driver::bench_start::calculator(services),
            Some("--schedule") if args.next().is_none() => driver::bench_start::schedule_only(),
            _ => Err("Usage: hyprdrv bench-start [--schedule]".into()),
        },
        #[cfg(target_os = "macos")]
        None | Some("talk") => match args.next().as_deref() {
            None => talk::run(services),
            Some("--check") if args.next().is_none() => voice::check(),
            _ => Err("talk accepts only --check".into()),
        },
        #[cfg(not(target_os = "macos"))]
        None | Some("talk") => Err("talk requires macOS".into()),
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
