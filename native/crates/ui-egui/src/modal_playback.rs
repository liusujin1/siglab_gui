pub(super) fn advance_frame(frame: i64, frame_count: i64) -> i64 {
    let frame_count = frame_count.clamp(8, 96);
    (frame.rem_euclid(frame_count) + 1) % frame_count
}
