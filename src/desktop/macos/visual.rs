//! One-shot visual evidence for ordinary text when both AX focus queries
//! return kAXErrorNoValue. Never authorize a key chord or clipboard paste.
use super::*;
use std::{cell::Cell, future::Future, time::Duration};

tokio::task_local! {
    static USED_VISUAL_FOCUS: Cell<bool>;
}

// Only callers that can return an unverified result may take this path.
pub(crate) async fn with_visual_focus<T>(input: impl Future<Output = T>) -> (T, bool) {
    USED_VISUAL_FOCUS
        .scope(Cell::new(false), async {
            (input.await, USED_VISUAL_FOCUS.with(Cell::get))
        })
        .await
}

unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> CFRef;
    fn AXUIElementCopyElementAtPosition(element: CFRef, x: f32, y: f32, hit: *mut CFRef) -> i32;
    fn CGRectEqualToRect(a: CGRect, b: CGRect) -> bool;
    fn CFEqual(left: CFRef, right: CFRef) -> u8;
    static kCFBooleanTrue: CFRef;
}

fn hit_test(
    system: &OwnedCF,
    window: &OwnedCF,
    point: CGPoint,
) -> Result<OwnedCF, ProtectedEntryReason> {
    unsafe {
        let mut hit = std::ptr::null();
        let status =
            AXUIElementCopyElementAtPosition(system.0, point.x as f32, point.y as f32, &mut hit);
        let hit = protected::ax_focus(status, (!hit.is_null()).then(|| OwnedCF(hit)))?
            .ok_or(UnknownFocus)?
            .element()?;
        hit.check_role()?;
        let parent = hit.attribute(c"AXWindow")?.ok_or(UnknownFocus)?.element()?;
        if CFEqual(parent.0, window.0) == 0 {
            return Err(UnknownFocus);
        }
        Ok(hit)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Click {
    point: CGPoint,
    window: (i32, u32, CGRect),
    at: Instant,
}

impl Click {
    pub(super) fn at(point: CGPoint) -> Option<Self> {
        Some(Self {
            point,
            window: screen::window_at(point)?,
            at: Instant::now(),
        })
    }

    fn check(self, caret: CGPoint) -> Result<(), ProtectedEntryReason> {
        let system = trusted_system()?;
        if self.at.elapsed() > Duration::from_secs(15)
            || cursor()
                .ok()
                .is_none_or(|p| p.x != self.point.x || p.y != self.point.y)
            || screen::window_at(self.point).is_none_or(|(pid, id, bounds)| {
                pid != self.window.0
                    || id != self.window.1
                    || !unsafe { CGRectEqualToRect(bounds, self.window.2) }
            })
            || !self.window.2.contains(&caret)
            || system.attribute(c"AXFocusedUIElement")?.is_some()
        {
            return Err(UnknownFocus);
        }
        let app = unsafe { AXUIElementCreateApplication(self.window.0) };
        if app.is_null() {
            return Err(UnknownFocus);
        }
        let app = OwnedCF(app).element()?;
        if app.attribute(c"AXFrontmost")?.ok_or(UnknownFocus)?.0 != unsafe { kCFBooleanTrue }
            || app.attribute(c"AXFocusedUIElement")?.is_some()
        {
            return Err(UnknownFocus);
        }
        let window = app
            .attribute(c"AXFocusedWindow")?
            .ok_or(UnknownFocus)?
            .element()?;
        let clicked = hit_test(&system, &window, self.point)?;
        if caret.x != self.point.x || caret.y != self.point.y {
            let target = hit_test(&system, &window, caret)?;
            if unsafe { CFEqual(clicked.0, target.0) } == 0 {
                return Err(UnknownFocus);
            }
        }
        Ok(())
    }

    async fn detect(self) -> Result<Target, ProtectedEntryReason> {
        let display = screens()
            .map_err(|_| UnknownFocus)?
            .into_iter()
            .find(|s| s.points.contains(&self.point))
            .ok_or(UnknownFocus)?;
        let scale = display.scale.round() as u32;
        let (px, py) = display.to_pixels(self.point);
        let (x, y) = (
            (px - display.pixels.x) as u32,
            (py - display.pixels.y) as u32,
        );
        let (left, top) = (x.saturating_sub(184 * scale), y.saturating_sub(26 * scale));
        let right = (x + 36 * scale).min(display.pixels.width);
        let bottom = (y + 26 * scale).min(display.pixels.height);
        if right <= left || bottom <= top {
            return Err(UnknownFocus);
        }
        // Capture workers only read pixels. Cancellation drops the input future
        // and no worker can subsequently post keys.
        let sample = || async {
            tokio::task::spawn_blocking(move || {
                self.check(self.point)?;
                let frame =
                    screen::capture(&[display], display.pixels).map_err(|_| UnknownFocus)?;
                Ok::<_, ProtectedEntryReason>(
                    image::imageops::crop_imm(&frame, left, top, right - left, bottom - top)
                        .to_image(),
                )
            })
            .await
            .map_err(|_| UnknownFocus)?
        };
        let mut blink = caret::Blink::new(sample().await?, (x - left, y - top), scale);
        let start = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(90)).await;
            let frame = sample().await?;
            if blink.observe(&frame, start.elapsed()).ok_or(UnknownFocus)? {
                let (cx, cy) = blink.position().ok_or(UnknownFocus)?;
                let caret = display.to_point(
                    display.pixels.x + (left + cx) as i32,
                    display.pixels.y + (top + cy) as i32,
                );
                return Ok(Target {
                    click: self,
                    caret,
                    display,
                });
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Target {
    click: Click,
    caret: CGPoint,
    display: Screen,
}

impl Target {
    fn recheck(&self) -> Result<(), ProtectedEntryReason> {
        if !screens().map_err(|_| UnknownFocus)?.iter().any(|s| {
            s.info() == self.display.info()
                && unsafe { CGRectEqualToRect(s.points, self.display.points) }
        }) {
            return Err(UnknownFocus);
        }
        self.click.check(self.caret)
    }
}

fn eligible(text: &str) -> bool {
    USED_VISUAL_FOCUS.try_with(Cell::get) == Ok(false)
        && !text.is_empty()
        && text.chars().count() <= 256
        && !text.chars().any(char::is_control)
        && !crate::config::memory::contains_sensitive_memory(text)
}

async fn confirm(click: Option<Click>, text: &str) -> Result<Target, ProtectedEntryReason> {
    if !eligible(text) {
        return Err(UnknownFocus);
    }
    let target = tokio::time::timeout(
        Duration::from_millis(1800),
        click.ok_or(UnknownFocus)?.detect(),
    )
    .await
    .map_err(|_| UnknownFocus)??;
    USED_VISUAL_FOCUS.with(|used| used.set(true));
    Ok(target)
}

pub(super) async fn type_checked(
    desktop: &MacDesktop,
    text: &str,
    mut send: impl FnMut(char) -> Result<(), DesktopError>,
) -> Result<(), DesktopError> {
    let click = desktop.input.lock().unwrap().last_click.take();
    if entry_focus().map_err(blocked)? == Focus::Known {
        return driver::type_chars(text, |ch| {
            check_protected_entry()?;
            send(ch)
        })
        .await;
    }
    let target = confirm(click, text).await.map_err(blocked)?;
    for ch in text.chars() {
        // Keep the expensive window lookup cancellable. Only the action
        // future may send events, after a final secure-input check.
        tokio::task::spawn_blocking(move || target.recheck())
            .await
            .map_err(|_| blocked(UnknownFocus))?
            .map_err(blocked)?;
        if entry_focus().map_err(blocked)? != Focus::Missing {
            return Err(blocked(UnknownFocus));
        }
        send(ch)?;
        tokio::task::yield_now().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_one_short_plain_text_action_can_use_a_click() {
        assert!(!eligible("sample"));
        let (_, used) = with_visual_focus(async {
            assert!(eligible("検索"));
            assert!(eligible("1"));
            for text in [
                "",
                "one\ntwo",
                "a\tb",
                "password=test",
                "Bearer abc",
                &"x".repeat(257),
            ] {
                assert!(!eligible(text));
            }
            assert!(matches!(confirm(None, "sample").await, Err(UnknownFocus)));
            USED_VISUAL_FOCUS.with(|used| used.set(true));
            assert!(!eligible("again"));
        })
        .await;
        assert!(used);
        assert_eq!(
            with_visual_focus(async { eligible("next") }).await,
            (true, false)
        );
        assert!(!eligible("sample"));
    }

    #[tokio::test]
    #[ignore = "requires Screen Recording and Accessibility, with the pointer inside a focused custom field that reports no AX focus"]
    async fn visual_focus_live_probe_without_typing() {
        let desktop = MacDesktop::new().unwrap();
        let _ = desktop.active_window().unwrap();
        assert_eq!(entry_focus(), Ok(Focus::Missing));
        let click = Click::at(cursor().unwrap()).expect("point inside a visible window");
        desktop.input.lock().unwrap().pending_click = Some(click);
        desktop.record(Primitive::Click {
            point: NormPoint { x: 0.5, y: 0.5 },
            count: 1,
            button: MouseButton::Left,
        });
        let mut received = String::new();
        let (result, used) = with_visual_focus(type_checked(&desktop, "検索1", |ch| {
            received.push(ch);
            Ok(())
        }))
        .await;
        result.expect("stable destination and blinking caret");
        assert!(used);
        assert_eq!(received, "検索1");
        let (again, used) =
            with_visual_focus(type_checked(&desktop, "1", |_| panic!("click reused"))).await;
        assert!(again.is_err());
        assert!(!used);
        assert!(desktop.before_key("1", true).is_err());
    }
}
