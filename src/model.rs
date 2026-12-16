//! Search state has no platform handles, commands or activation capability.
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(self) -> f64 {
        self.x + self.w
    }
    pub fn bottom(self) -> f64 {
        self.y + self.h
    }
    pub fn center(self) -> (f64, f64) {
        (self.x + self.w / 2., self.y + self.h / 2.)
    }
    pub fn contains(self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn intersect(&self, other: &Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let w = self.right().min(other.right()) - x;
        let h = self.bottom().min(other.bottom()) - y;
        (w > 0. && h > 0.).then(|| Self::new(x, y, w, h))
    }
    pub fn relative_to(self, display: Self) -> Self {
        Self::new(self.x - display.x, self.y - display.y, self.w, self.h)
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Control {
    pub name: String,
    pub keywords: Vec<String>,
    pub frame: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Permission,
    Unavailable,
    Changed,
    Timeout,
    Empty,
    Cancelled,
    Busy,
}

impl Problem {
    pub fn message(self) -> &'static str {
        match self {
            Self::Permission => "Allow Accessibility in System Settings, then retry",
            Self::Unavailable => "Can't read this window. Try another app.",
            Self::Changed => "Window changed. Open the guide again.",
            Self::Timeout => "Window took too long to respond. Try again.",
            Self::Empty => "No searchable controls in this window",
            Self::Cancelled => "Search cancelled",
            Self::Busy => "Still finishing the last search. Try again.",
        }
    }
}

pub type FocusCheck = fn(u32, u64, Rect) -> Result<Option<u64>, Problem>;
pub type Rank = fn(&[Control], &str) -> Vec<usize>;

#[derive(Clone, Copy)]
pub struct Services {
    pub check_focus: FocusCheck,
    pub rank: Rank,
}

impl Default for Services {
    fn default() -> Self {
        Self {
            check_focus: |_, _, _| Ok(None),
            rank: prefix_rank,
        }
    }
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
}

// Rank exact names above name prefixes, then other words and descriptions.
// Every search term must match. A match never implies permission to act.
fn prefix_rank(items: &[Control], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let terms: Vec<_> = words(&query).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut ranked: Vec<_> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let name = item.name.to_lowercase();
            let other = item.keywords.join(" ").to_lowercase();
            let mut score = if name == query {
                0
            } else if name.starts_with(&query) {
                1
            } else {
                2
            };
            for term in &terms {
                if words(&name).any(|w| w.starts_with(term)) {
                    continue;
                }
                if !words(&other).any(|w| w.starts_with(term)) {
                    return None;
                }
                score = 3;
            }
            Some((score, i))
        })
        .collect();
    ranked.sort_unstable();
    ranked.into_iter().map(|(_, i)| i).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Scanning,
    Ready,
    Error(Problem),
}

pub struct Search {
    pub query: String,
    pub state: State,
    rank: Rank,
    controls: Vec<Control>,
    matches: Vec<usize>,
    selected: usize,
    replace: bool,
}

impl Search {
    pub fn new(rank: Rank) -> Self {
        Self {
            query: String::new(),
            state: State::Scanning,
            rank,
            controls: vec![],
            matches: vec![],
            selected: 0,
            replace: false,
        }
    }
    pub fn set_controls(&mut self, controls: Vec<Control>) {
        if controls.is_empty() {
            self.fail(Problem::Empty);
            return;
        }
        if self.controls == controls {
            return;
        }
        self.controls = controls;
        self.state = State::Ready;
        self.search();
    }
    pub fn fail(&mut self, problem: Problem) {
        self.controls.clear();
        self.clear();
        self.state = State::Error(problem);
    }
    fn search(&mut self) {
        self.selected = 0;
        let q = self.query.trim();
        self.matches.clear();
        if !q.is_empty() {
            self.matches = (self.rank)(&self.controls, q);
            let mut seen = vec![false; self.controls.len()];
            self.matches
                .retain(|&i| i < seen.len() && !std::mem::replace(&mut seen[i], true));
        }
    }
    pub fn example(&mut self, query: &str) {
        self.clear();
        self.type_text(query);
        self.replace = true;
    }
    pub fn type_text(&mut self, input: &str) {
        if self.replace {
            self.clear();
        }
        for g in input.graphemes(true) {
            if self.query.len() + g.len() > 128 {
                break;
            }
            if !g.chars().any(|c| {
                c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            }) {
                self.query.push_str(g);
            }
        }
        self.search();
    }
    pub fn backspace(&mut self) {
        self.replace = false;
        if let Some((i, _)) = self.query.grapheme_indices(true).next_back() {
            self.query.truncate(i);
            self.search();
        }
    }
    pub fn clear(&mut self) {
        self.replace = false;
        self.query.clear();
        self.selected = 0;
        self.matches.clear();
    }
    pub fn cycle(&mut self, back: bool) {
        let n = self.matches.len();
        if n > 0 {
            self.selected = (self.selected + if back { n - 1 } else { 1 }) % n
        }
    }
    pub fn targets(&self) -> impl Iterator<Item = &Control> {
        // Draw at most six rings. Cycling reaches every match.
        self.matches
            .iter()
            .cycle()
            .skip(self.selected)
            .take(self.matches.len().min(6))
            .map(|&i| &self.controls[i])
    }
    pub fn status(&self) -> String {
        match self.state {
            State::Scanning => "Scanning…".into(),
            State::Error(reason) => reason.message().into(),
            State::Ready if self.query.trim().is_empty() => {
                format!("{} controls", self.controls.len())
            }
            State::Ready => match self.matches.len() {
                0 => "No match".into(),
                1 => "1 match".into(),
                n => format!("{} of {n}", self.selected + 1),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample() -> Search {
        let mut s = Search::new(prefix_rank);
        s.set_controls(crate::fixture::controls());
        s
    }
    #[test]
    fn unicode_edits_and_bounded_input() {
        let mut s = sample();
        s.type_text("e\u{301}");
        s.backspace();
        assert_eq!(s.query, "");
        s.type_text(&"ä".repeat(90));
        assert_eq!(s.query.len(), 128);
        s.clear();
        s.type_text("\n\r\u{202e}");
        assert!(s.query.is_empty());
    }
    #[test]
    fn query_edits_and_cycles_never_activate() {
        let mut s = sample();
        s.example("Export");
        s.type_text("EDIT");
        assert_eq!(s.status(), "1 of 2");
        s.cycle(true);
        assert_eq!(s.targets().next().unwrap().name, "Split");
        s.set_controls(crate::fixture::controls());
        assert_eq!(s.status(), "2 of 2");
        s.cycle(false);
        assert_eq!(s.status(), "1 of 2");
        s.type_text(" tri");
        assert_eq!(s.status(), "1 match");
        s.type_text("x");
        assert_eq!(s.status(), "No match");
    }
    #[test]
    fn stale_targets_removed_on_change_error_and_empty() {
        let mut s = sample();
        s.type_text("exp");
        assert_eq!(s.status(), "1 match");
        let mut items = crate::fixture::controls();
        items.pop();
        s.set_controls(items);
        assert_eq!(s.targets().count(), 0);
        s.set_controls(crate::fixture::controls());
        s.fail(Problem::Changed);
        assert_eq!(s.targets().count(), 0);
        assert!(s.query.is_empty());
        s.set_controls(vec![]);
        assert_eq!(s.state, State::Error(Problem::Empty));
    }
    #[test]
    fn coordinates_are_global_points() {
        let display = Rect::new(-1440., -180., 1440., 900.);
        let f = Rect::new(-30., -70., 45., 24.);
        assert_eq!(
            display.intersect(&f).unwrap().relative_to(display),
            Rect::new(1410., 110., 30., 24.)
        );
        assert!(display.contains(f.center()));
        assert!(!display.contains((0., -70.)));
    }
    #[test]
    fn cap_rings_and_cycle_all_valid_distinct_matches() {
        let mut s = Search::new(|_, _| vec![77, 3, 3, 4, 0, 1, 2, 5, 6]);
        s.set_controls(
            (0..7)
                .map(|i| Control {
                    name: i.to_string(),
                    keywords: vec![],
                    frame: Rect::default(),
                })
                .collect(),
        );
        s.type_text("a");
        assert_eq!(s.targets().count(), 6);
        s.cycle(true);
        assert_eq!(s.status(), "7 of 7");
        assert_eq!(s.targets().next().unwrap().name, "6");
    }
}
