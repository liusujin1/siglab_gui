pub fn selected_force<'a>(keys: &'a [&'a str], previous: Option<&str>) -> Option<&'a str> {
    if let [only] = keys {
        return Some(only);
    }
    keys.iter().copied().find(|key| Some(*key) == previous)
}
