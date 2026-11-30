use std::path::PathBuf;

#[derive(Clone)]
pub struct LoadOutcome {
    pub path: PathBuf,
    pub result: std::result::Result<(), String>,
}

#[derive(Clone, Default)]
pub struct LoadReport {
    pub total: usize,
    pub outcomes: Vec<LoadOutcome>,
    pub finished: bool,
    pub refreshing: bool,
    pub skipped: Vec<PathBuf>,
    pub stopped_on_error: bool,
}

impl LoadReport {
    fn successes(&self) -> usize {
        self.outcomes.iter().filter(|item| item.result.is_ok()).count()
    }

    pub fn summary(&self) -> String {
        let action = if self.refreshing { "刷新数据" } else { "批量导入" };
        if self.finished {
            let successes = self.successes();
            let failures = self.outcomes.len() - successes;
            let outcome = if self.stopped_on_error { "已停止" } else { "完成" };
            format!("{action}{outcome} · 成功 {successes} · 失败 {failures} · 跳过 {}", self.skipped.len())
        } else {
            format!("正在{action} {}/{}", self.outcomes.len() + 1, self.total)
        }
    }

    pub fn detail_summary(&self) -> String {
        let successes = self.successes();
        let unsuccessful = self.outcomes.len() - successes + self.skipped.len();
        format!("成功 {successes}，跳过/失败 {unsuccessful}")
    }

    pub fn detail_text(&self) -> String {
        let mut lines: Vec<_> = self.outcomes.iter().map(|item| {
            let name = item.path.file_name().unwrap_or(item.path.as_os_str()).to_string_lossy();
            match &item.result {
                Ok(()) => format!("[成功] {name}"),
                Err(error) if error.is_empty() => format!("[失败] {name}"),
                Err(error) => format!("[失败] {name}: {error}"),
            }
        }).collect();
        lines.extend(self.skipped.iter().map(|path| {
            let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
            let reason = if self.stopped_on_error { "上一文件加载失败，未读取" } else { "用户取消加载" };
            format!("[跳过] {name}: {reason}")
        }));
        lines.join("\n")
    }
}
