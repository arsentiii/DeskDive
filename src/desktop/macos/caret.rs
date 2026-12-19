//! A focus hint must blink in place. A static line, a single repaint or a
//! moving selection does not establish that a text field is active.
use image::RgbaImage;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stroke {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

pub(super) struct Blink {
    first: RgbaImage,
    click: (u32, u32),
    scale: u32,
    changed: Option<(Stroke, Duration)>,
}

impl Blink {
    pub(super) fn new(first: RgbaImage, click: (u32, u32), scale: u32) -> Self {
        Self {
            first,
            click,
            scale,
            changed: None,
        }
    }

    pub(super) fn position(&self) -> Option<(u32, u32)> {
        let (stroke, _) = self.changed?;
        Some((stroke.left, (stroke.top + stroke.bottom) / 2))
    }

    // Compare with the same baseline throughout. Reject unrelated motion in
    // this small crop instead of selecting a convenient column of pixels.
    pub(super) fn observe(&mut self, frame: &RgbaImage, elapsed: Duration) -> Option<bool> {
        let (w, h) = self.first.dimensions();
        if frame.dimensions() != (w, h) || !(1..=4).contains(&self.scale) {
            return None;
        }
        let mut stroke = Stroke {
            left: w,
            top: h,
            right: 0,
            bottom: 0,
        };
        let mut count = 0;
        for ((x, y, a), b) in self.first.enumerate_pixels().zip(frame.pixels()) {
            if (0..3).all(|c| a[c].abs_diff(b[c]) < 32) {
                continue;
            }
            count += 1;
            stroke.left = stroke.left.min(x);
            stroke.right = stroke.right.max(x);
            stroke.top = stroke.top.min(y);
            stroke.bottom = stroke.bottom.max(y);
            if stroke.right - stroke.left >= 2 * self.scale
                || stroke.bottom - stroke.top >= 36 * self.scale
            {
                return None;
            }
        }
        if count == 0 {
            return match self.changed {
                None => Some(false),
                Some((_, at)) => {
                    let gap = elapsed.checked_sub(at)?;
                    if !(180..=950).contains(&gap.as_millis()) {
                        return None;
                    }
                    Some(true)
                }
            };
        }
        let height = stroke.bottom - stroke.top + 1;
        let width = stroke.right - stroke.left + 1;
        let (cx, cy) = self.click;
        if height < 8 * self.scale
            || height < width * 5
            || count * 4 < width * height * 3
            || cy.saturating_add(4 * self.scale) < stroke.top
            || cy > stroke.bottom + 4 * self.scale
            || cx.abs_diff(stroke.left) > 180 * self.scale
            || stroke.left > cx + 32 * self.scale
            || stroke.top == 0
            || stroke.bottom + 1 == h
            || stroke.left == 0
            || stroke.right + 1 == w
        {
            return None;
        }
        let (previous, _) = *self.changed.get_or_insert((stroke, elapsed));
        (previous == stroke).then_some(false)
    }
}
