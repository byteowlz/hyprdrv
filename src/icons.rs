//! Google Material Symbols Sharp, weight 400, under Apache-2.0.
//! These are the monochrome path bodies from @material-symbols/svg-400
//! 0.48.3. Rune scales from (0, 0), so account_tree and the two chevrons
//! have their absolute Y coordinates shifted by +960 from the source SVGs.
//! Relative offsets and the original square dimensions are unchanged.
use rune::Icon;

// Keep the license with the vectors in source distributions.
const _: &str = include_str!("material-symbols-Apache-2.0.txt");

pub(super) const MIC: Icon = Icon {
    name: "mic",
    view: 24.0,
    body: r#"<path fill="currentColor" d="M9.875 13.125Q9 12.25 9 11V5q0-1.25.875-2.125T12 2t2.125.875T15 5v6q0 1.25-.875 2.125T12 14t-2.125-.875M11 21v-3.075q-2.6-.35-4.3-2.325T5 11h2q0 2.075 1.463 3.538T12 16t3.538-1.463T17 11h2q0 2.625-1.7 4.6T13 17.925V21z"/>"#,
};

pub(super) const SETTINGS: Icon = Icon {
    name: "settings",
    view: 24.0,
    body: r#"<path fill="currentColor" d="m9.25 22l-.4-3.2q-.325-.125-.612-.3t-.563-.375L4.7 19.375l-2.75-4.75l2.575-1.95Q4.5 12.5 4.5 12.338v-.675q0-.163.025-.338L1.95 9.375l2.75-4.75l2.975 1.25q.275-.2.575-.375t.6-.3l.4-3.2h5.5l.4 3.2q.325.125.613.3t.562.375l2.975-1.25l2.75 4.75l-2.575 1.95q.025.175.025.338v.674q0 .163-.05.338l2.575 1.95l-2.75 4.75l-2.95-1.25q-.275.2-.575.375t-.6.3l-.4 3.2zm2.8-6.5q1.45 0 2.475-1.025T15.55 12t-1.025-2.475T12.05 8.5q-1.475 0-2.488 1.025T8.55 12t1.013 2.475T12.05 15.5"/>"#,
};

pub(super) const CLOSE: Icon = Icon {
    name: "close",
    view: 24.0,
    body: r#"<path fill="currentColor" d="M6.4 19L5 17.6l5.6-5.6L5 6.4L6.4 5l5.6 5.6L17.6 5L19 6.4L13.4 12l5.6 5.6l-1.4 1.4l-5.6-5.6z"/>"#,
};

pub(super) const STOP: Icon = Icon {
    name: "stop",
    view: 24.0,
    body: r#"<path fill="currentColor" d="M6 18V6h12v12z"/>"#,
};

pub(super) const QUEUED: Icon = Icon {
    name: "schedule",
    view: 24.0,
    body: r#"<path fill="currentColor" d="m15.3 16.7l1.4-1.4l-3.7-3.7V7h-2v5.4zM12 22q-2.075 0-3.9-.788t-3.175-2.137T2.788 15.9T2 12t.788-3.9t2.137-3.175T8.1 2.788T12 2t3.9.788t3.175 2.137T21.213 8.1T22 12t-.788 3.9t-2.137 3.175t-3.175 2.138T12 22"/>"#,
};

pub(super) const SESSIONS: Icon = Icon {
    name: "layers",
    view: 24.0,
    body: r#"<path fill="currentColor" d="m12 21.05l-9-7l1.65-1.25L12 18.5l7.35-5.7L21 14.05zM12 16L3 9l9-7l9 7z"/>"#,
};

pub(super) const BRANCH: Icon = Icon {
    name: "account_tree",
    view: 960.0,
    body: r#"<path fill="currentColor" d="M604 840v-125H450v-410h-93v130H80v-315h277v125h247v-125h276v315H604v-130h-94v350h94v-130h276v315H604ZM140 180v195-195Zm524 405v195-195Zm0-405v195-195Zm0 195h156v-195H664v195Zm0 405h156v-195H664v195ZM140 375h157v-195H140v195Z"/>"#,
};

pub(super) const LINK: Icon = Icon {
    name: "link",
    view: 24.0,
    body: r#"<path fill="currentColor" d="M11 17H7q-2.075 0-3.537-1.463T2 12t1.463-3.537T7 7h4v2H7q-1.25 0-2.125.875T4 12t.875 2.125T7 15h4zm-3-4v-2h8v2zm5 4v-2h4q1.25 0 2.125-.875T20 12t-.875-2.125T17 9h-4V7h4q2.075 0 3.538 1.463T22 12t-1.463 3.538T17 17z"/>"#,
};

pub(super) const FORWARD: Icon = Icon {
    name: "chevron_right",
    view: 960.0,
    body: r#"<path fill="currentColor" d="M530 479 332 281l43-43 241 241-241 241-43-43 198-198Z"/>"#,
};

pub(super) const BACK: Icon = Icon {
    name: "chevron_left",
    view: 960.0,
    body: r#"<path fill="currentColor" d="M561 720 320 479l241-241 43 43-198 198 198 198-43 43Z"/>"#,
};

pub(super) const SEND: Icon = Icon {
    name: "send",
    view: 24.0,
    body: r#"<path fill="currentColor" d="M3 20v-6l8-2l-8-2V4l19 8z"/>"#,
};

pub(super) const CHECK: Icon = Icon {
    name: "check",
    view: 24.0,
    body: r#"<path fill="currentColor" d="m9.55 18l-5.7-5.7l1.425-1.425L9.55 15.15l9.175-9.175L20.15 7.4z"/>"#,
};

pub(super) const REFRESH: Icon = Icon {
    name: "refresh",
    view: 24.0,
    body: r#"<path fill="currentColor" d="M12 20q-3.35 0-5.675-2.325T4 12t2.325-5.675T12 4q1.725 0 3.3.712T18 6.75V4h2v7h-7V9h4.2q-.8-1.4-2.187-2.2T12 6Q9.5 6 7.75 7.75T6 12t1.75 4.25T12 18q1.925 0 3.475-1.1T17.65 14h2.1q-.7 2.65-2.85 4.325T12 20"/>"#,
};

pub(super) const SEARCH: Icon = Icon {
    name: "search",
    view: 24.0,
    body: r#"<path fill="currentColor" d="m19.6 21l-6.3-6.3q-.75.6-1.725.95T9.5 16q-2.725 0-4.612-1.888T3 9.5t1.888-4.612T9.5 3t4.613 1.888T16 9.5q0 1.1-.35 2.075T14.7 13.3l6.3 6.3zM9.5 14q1.875 0 3.188-1.312T14 9.5t-1.312-3.187T9.5 5T6.313 6.313T5 9.5t1.313 3.188T9.5 14"/>"#,
};

#[cfg(test)]
mod tests {
    use rune::text::icon_coverage;

    use super::*;

    #[test]
    fn all_symbols_rasterize_inside_their_frames() {
        for symbol in [
            &MIC, &SETTINGS, &CLOSE, &STOP, &QUEUED, &SESSIONS, &BRANCH, &LINK, &FORWARD, &BACK,
            &SEND, &CHECK, &REFRESH, &SEARCH,
        ] {
            for size in [16, 24] {
                let pixels = icon_coverage(symbol, size);
                let width = size as usize;
                assert!(
                    pixels.iter().filter(|&&p| p > 32).count() > 8,
                    "{}",
                    symbol.name
                );
                for edge in [0, width - 1] {
                    for i in 0..width {
                        assert_eq!(pixels[edge * width + i], 0, "{}", symbol.name);
                        assert_eq!(pixels[i * width + edge], 0, "{}", symbol.name);
                    }
                }
            }
        }
    }

    #[test]
    fn translated_paths_preserve_chevron_direction_and_branch_cutouts() {
        let back = icon_coverage(&BACK, 96);
        let forward = icon_coverage(&FORWARD, 96);
        assert!(back[48 * 96 + 36] > 200 && back[48 * 96 + 56] == 0);
        assert!(forward[48 * 96 + 56] > 200 && forward[48 * 96 + 36] == 0);

        let branch = icon_coverage(&BRANCH, 96);
        for (x, y) in [(21, 28), (74, 28), (74, 68)] {
            assert_eq!(branch[y * 96 + x], 0);
            assert!(branch[y * 96 + x - 11] > 200);
        }
    }
}
