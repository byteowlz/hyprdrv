//! Control geometry for unit tests only.
use crate::model::{Control, Rect};

pub fn controls() -> Vec<Control> {
    [
        ("Trim", "edit", 416., 70.),
        ("Split", "edit", 506., 70.),
        ("Share", "output", 596., 78.),
        ("Export", "output", 694., 88.),
    ]
    .into_iter()
    .map(|(name, keyword, x, width)| Control {
        name: name.into(),
        keywords: vec![keyword.into()],
        frame: Rect::new(x, 126., width, 34.),
    })
    .collect()
}
