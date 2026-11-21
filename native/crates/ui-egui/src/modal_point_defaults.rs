pub(super) fn default_channels(frf_count: i64, has_pair: bool) -> [usize; 3] {
    if !(0..4).contains(&frf_count) || has_pair {
        [2, 3, 4]
    } else {
        [1, 2, 3]
    }
}
