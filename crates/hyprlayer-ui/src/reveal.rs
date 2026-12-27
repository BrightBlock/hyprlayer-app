use gpui::ScrollHandle;

pub fn reveal_offset(handle: &ScrollHandle, at: usize, count: usize, nudge: f32) -> Option<f32> {
    let last = count.checked_sub(1)?;
    let laid_out =
        handle.bounds_for_item(last).is_some() && handle.bounds_for_item(count).is_none();
    let item = handle.bounds_for_item(at).filter(|_| laid_out)?;
    let view = handle.bounds();
    let x = f32::from(handle.offset().x);
    let (left, right) = (f32::from(item.left()), f32::from(item.right()));
    let start = f32::from(view.left()) + if at > 0 { nudge } else { 0.0 };
    let end = f32::from(view.right()) - if at < last { nudge } else { 0.0 };
    let to = match () {
        _ if right - left > end - start || left + x < start => start - left,
        _ if right + x > end => end - right,
        _ => x,
    };
    Some(to.clamp(-f32::from(handle.max_offset().x), 0.0))
}
