pub fn header(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = safe.trim_matches('_');
    if safe.is_empty() {
        "trace".into()
    } else {
        safe.into()
    }
}

pub fn stem(template: &str, name: &str, mode: &str) -> String {
    let rendered = render(template, name, mode).unwrap_or_else(|| format!("{name}_{mode}"));
    header(&rendered).to_lowercase().chars().take(48).collect()
}

fn render(template: &str, name: &str, mode: &str) -> Option<String> {
    let mut chars = template.chars().peekable();
    let mut text = String::new();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.next_if_eq(&'{').is_some() => text.push('{'),
            '}' if chars.next_if_eq(&'}').is_some() => text.push('}'),
            '{' => {
                let mut field = String::new();
                loop {
                    match chars.next()? {
                        '}' => break,
                        c => field.push(c),
                    }
                }
                text.push_str(match field.as_str() {
                    "name" => name,
                    "mode" => mode,
                    _ => return None,
                });
            }
            '}' => return None,
            c => text.push(c),
        }
    }
    Some(text)
}
