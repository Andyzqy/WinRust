//! Keep hit testing on the original grid. Only the painted cards and their live DWM
//! destinations move until mouse-up commits the permutation.
use super::*;
use super::preview_state::{DRAG_CARD, PV, PreviewCard, PvState, move_card};

pub(super) const TIMER: usize = 3;
struct Motion {
    slots: Vec<RECT>,
    from: usize,
    to: usize,
    settling: bool,
    last: u64,
    animate: bool,
    media_pending: bool,
}
thread_local! {
    static ACTIVE: RefCell<Option<Motion>> = const { RefCell::new(None) };
}

pub(super) fn lifted() -> Option<usize> {
    ACTIVE.with_borrow(|a| a.as_ref().map(|m| m.from))
}

pub(super) fn defer_media() -> bool {
    ACTIVE.with_borrow_mut(|a| a.as_mut().is_some_and(|m| { m.media_pending = true; true }))
}

fn slot(i: usize, from: usize, to: usize) -> usize {
    if i == from { to }
    else if from < i && i <= to { i - 1 }
    else if to <= i && i < from { i + 1 }
    else { i }
}

fn target(slots: &[RECT], first: usize, x: i32, y: i32) -> Option<usize> {
    // Allow drops in the narrow gap between adjacent cards, not on a snap group.
    let row = slots.iter().enumerate().skip(first).filter(|(_, r)| y >= r.top && y < r.bottom);
    let left = row.clone().next()?.1.left;
    let right = row.clone().next_back()?.1.right;
    if x < left || x >= right { return None; }
    row.min_by_key(|(_, r)| (2 * x - r.left - r.right).abs()).map(|(k, _)| k)
}

fn shift(r: &mut RECT, dx: i32, dy: i32) {
    r.left += dx;
    r.right += dx;
    r.top += dy;
    r.bottom += dy;
}

unsafe fn place(p: &mut PvState, i: usize, x: i32, y: i32) {
    let r = &mut p.rects[i];
    let (dx, dy) = (x - r.left, y - r.top);
    if dx == 0 && dy == 0 { return; }
    shift(r, dx, dy);
    for t in p.thumbs[i].iter_mut().flatten() {
        shift(&mut t.destination, dx, dy);
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION, rcDestination: t.destination, ..zeroed()
        };
        DwmUpdateThumbnailProperties(t.id, &props);
    }
}

pub(super) unsafe fn reset(hwnd: HWND) {
    if ACTIVE.take().is_some() { KillTimer(hwnd, TIMER); }
    if DRAG_CARD.take().is_some() && GetCapture() == hwnd { ReleaseCapture(); }
}

pub(super) unsafe fn finish_motion(hwnd: HWND) {
    let Some(m) = ACTIVE.take() else { return };
    KillTimer(hwnd, TIMER);
    PV.with_borrow_mut(|p| {
        for (i, r) in m.slots.iter().take(p.rects.len()).enumerate() {
            place(p, i, r.left, r.top);
        }
    });
    InvalidateRect(hwnd, null(), 0);
    if m.media_pending { PostMessageW(hwnd, PV_MEDIA_REFRESH, 0, 0); }
}

fn step(delta: i32, fraction: f32) -> i32 {
    delta.signum() * (delta.abs() as f32 * fraction).ceil() as i32
}

pub(super) unsafe fn tick(hwnd: HWND) {
    let mut moving = false;
    let mut settling = false;
    ACTIVE.with_borrow_mut(|a| {
        let Some(m) = a else { return };
        settling = m.settling;
        let now = now_ms();
        let dt = now.saturating_sub(m.last).max(1);
        m.last = now;
        let fraction = if m.animate { 1.0 - (-(dt as f32) / 42.0).exp() } else { 1.0 };
        PV.with_borrow_mut(|p| {
            for i in 0..p.rects.len() {
                if !settling && i == m.from { continue; }
                let dest = m.slots[slot(i, m.from, m.to)];
                let r = p.rects[i];
                let x = r.left + step(dest.left - r.left, fraction);
                let y = r.top + step(dest.top - r.top, fraction);
                moving |= x != dest.left || y != dest.top;
                place(p, i, x, y);
            }
        });
    });
    if !moving {
        KillTimer(hwnd, TIMER);
        if settling { finish_motion(hwnd); return; }
    }
    InvalidateRect(hwnd, null(), 0);
}

unsafe fn animate(hwnd: HWND) {
    if SetTimer(hwnd, TIMER, 16, None) == 0 {
        ACTIVE.with_borrow_mut(|a| { if let Some(m) = a { m.animate = false; } });
    }
    tick(hwnd);
}

pub(super) unsafe fn motion(hwnd: HWND, x: i32, y: i32) -> bool {
    let Some((w, sx, sy)) = DRAG_CARD.get() else { return false };
    if lifted().is_none() {
        if (x - sx).abs().max((y - sy).abs()) < sc(4) { return false; }
        let Some((from, slots)) = PV.with_borrow(|p| {
            p.cards.iter().position(|c| c.window_hwnd() == Some(w)).map(|i| (i, p.rects.clone()))
        }) else { return false };
        // Register once on pickup so the moving live image stacks above its neighbours.
        let area = PV.with_borrow(|p| preview_area_with(&slots[from], p.media[from]));
        let fresh = super::preview_draw::register_one_thumb(hwnd, w, area);
        if DRAG_CARD.get() != Some((w, sx, sy)) {
            if let Some(t) = fresh { DwmUnregisterThumbnail(t.id); }
            return false;
        }
        PV.with_borrow_mut(|p| {
            if let Some(t) = fresh && let Some(old) = p.thumbs[from][0].replace(t) { DwmUnregisterThumbnail(old.id); }
            p.sel = Some(from);
            p.media_hot = None;
        });
        ACTIVE.set(Some(Motion { slots, from, to: from, settling: false, last: now_ms(),
            animate: winrust_common::motion::enabled(), media_pending: false }));
    }
    let changed = ACTIVE.with_borrow_mut(|a| {
        let Some(m) = a else { return false };
        PV.with_borrow_mut(|p| {
            let first = p.cards.iter().take_while(|c| c.is_group()).count();
            let r = m.slots[m.from];
            let windows = &m.slots[first..];
            let left = windows.iter().map(|r| r.left).min().unwrap();
            let right = windows.iter().map(|r| r.left).max().unwrap();
            let top = windows[0].top;
            let bottom = windows[windows.len()-1].top;
            place(p, m.from, (r.left + x - sx).clamp(left, right), (r.top + y - sy).clamp(top, bottom));
            let to = target(&m.slots, first, x, y).unwrap_or(m.from);
            if m.to == to { return false; }
            m.to = to;
            m.last = now_ms();
            true
        })
    });
    if changed { animate(hwnd); } else { InvalidateRect(hwnd, null(), 0); }
    true
}

fn relocate<T>(v: &mut Vec<T>, from: usize, to: usize) {
    if v.is_empty() { return; }
    let value = v.remove(from);
    v.insert(to, value);
}

pub(super) unsafe fn drop_card(hwnd: HWND, x: i32, y: i32) -> bool {
    let Some((source, ..)) = DRAG_CARD.get() else { return false };
    let dragged = motion(hwnd, x, y);
    DRAG_CARD.set(None);
    if GetCapture() == hwnd { ReleaseCapture(); }
    if !dragged { return false; }
    ACTIVE.with_borrow_mut(|a| {
        let Some(m) = a else { return };
        PV.with_borrow_mut(|p| {
            let (from, to) = (m.from, m.to);
            if move_card(&mut p.cards, source, to) {
                relocate(&mut p.btns, from, to);
                relocate(&mut p.rects, from, to);
                relocate(&mut p.thumbs, from, to);
                relocate(&mut p.icons, from, to);
                relocate(&mut p.media, from, to);
                relocate(&mut p.tb, from, to);
                crate::buttons::order_previews(&p.cards.iter().filter_map(PreviewCard::window_hwnd).collect::<Vec<_>>());
                m.from = to;
            }
            m.to = m.from;
            p.sel = Some(m.from);
            m.settling = true;
            m.last = now_ms();
        });
    });
    animate(hwnd);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn neighbours_make_space_in_both_directions() {
        for from in 1..6 {
            for to in 1..6 {
                let mut order: Vec<_> = (0..6).collect();
                relocate(&mut order, from, to);
                for i in 0..6 { assert_eq!(order[slot(i, from, to)], i); }
            }
        }
    }
    #[test]
    fn hit_test_uses_fixed_slots_and_excludes_groups() {
        let r = |left, top| RECT { left, top, right: left + 100, bottom: top + 80 };
        let slots = [r(0,0), r(0,90), r(110,90), r(55,180)];
        assert_eq!(target(&slots, 1, 10, 10), None);
        assert_eq!(target(&slots, 1, 107, 110), Some(2));
        assert_eq!(target(&slots, 1, 70, 190), Some(3));
        assert_eq!(target(&slots, 1, 220, 190), None);
    }
    #[test]
    fn easing_reaches_the_exact_slot_without_overshoot() {
        for d in -500..=500 {
            let mut left = d;
            for _ in 0..24 { left -= step(left, 0.32); }
            assert_eq!(left, 0);
            assert_eq!(step(d, 1.0), d);
        }
    }
}
