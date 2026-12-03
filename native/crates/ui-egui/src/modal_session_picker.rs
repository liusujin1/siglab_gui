use crate::theme;
use std::path::{Path, PathBuf};

pub(crate) struct SessionPicker {
    directory: PathBuf,
    entries: Vec<(bool, PathBuf)>,
    path: String,
    error: Option<String>,
}

impl SessionPicker {
    pub(super) fn new(directory: Option<&Path>) -> Self {
        let mut picker = Self {
            directory: PathBuf::new(),
            entries: Vec::new(),
            path: String::new(),
            error: None,
        };
        let directory = directory
            .filter(|path| path.is_dir())
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        picker.set_directory(directory);
        picker
    }

    fn set_directory(&mut self, directory: PathBuf) {
        self.path = directory.to_string_lossy().into_owned();
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) => {
                self.error = Some(format!("无法读取文件夹：{error}"));
                return;
            }
        };
        self.directory = directory;
        self.error = None;
        self.entries = entries
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let path = entry.path();
                let directory = if let Ok(kind) = entry.file_type() {
                    kind.is_dir() || (kind.is_symlink() && path.is_dir())
                } else {
                    return None;
                };
                (directory || is_session_file(&path)).then_some((directory, path))
            })
            .collect();
        self.entries.sort_by_cached_key(|(directory, path)| {
            (
                !directory,
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .to_lowercase(),
            )
        });
    }

    fn submit(&mut self) -> Option<PathBuf> {
        let input = self.path.trim().trim_matches('"');
        if input.is_empty() {
            return None;
        }
        let path = self.directory.join(input);
        if path.is_dir() {
            self.set_directory(path);
        } else if is_session_file(&path) && path.is_file() {
            return Some(path);
        } else {
            self.error = Some("请选择有效的 .vnamodal 文件".into());
        }
        None
    }

    pub(super) fn render(&mut self, ctx: &egui::Context, busy: bool) -> (Option<PathBuf>, bool) {
        let id = egui::Id::new("modal_session_file_picker");
        let palette = theme::Palette::of(ctx.style().visuals.dark_mode);
        let mut open = true;
        let mut submit = false;
        let mut cancel =
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let mut folder = None;
        theme::modal_backdrop(ctx, id);
        theme::dialog_window(ctx, "打开模态会话")
            .id(id)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_width((ctx.screen_rect().width() - 32.).clamp(240., 530.))
            .resizable(false)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            self.directory.parent().is_some(),
                            egui::Button::new("上一级"),
                        )
                        .clicked()
                    {
                        folder = self.directory.parent().map(Path::to_path_buf);
                    }
                    #[cfg(windows)]
                    egui::ComboBox::from_id_source("modal_session_drives")
                        .selected_text("磁盘")
                        .show_ui(ui, |ui| {
                            // SAFETY: GetLogicalDrives has no pointer arguments and returns a drive-letter mask.
                            let drives = unsafe {
                                windows_sys::Win32::Storage::FileSystem::GetLogicalDrives()
                            };
                            for index in 0..26 {
                                if drives & (1 << index) != 0 {
                                    let root = format!("{}:\\", char::from(b'A' + index));
                                    if ui.selectable_label(false, &root).clicked() {
                                        folder = Some(root.into());
                                    }
                                }
                            }
                        });
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.path)
                            .desired_width(f32::INFINITY)
                            .hint_text("文件夹或会话文件路径"),
                    );
                    if edit.changed() {
                        self.error = None;
                    }
                    submit |=
                        edit.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                });
                theme::white_list_frame(palette).show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(240.)
                        .min_scrolled_height(200.)
                        .auto_shrink([false, false])
                        .show_rows(
                            ui,
                            ui.spacing().interact_size.y,
                            self.entries.len(),
                            |ui, rows| {
                                for (directory, path) in &self.entries[rows] {
                                    let name = path
                                        .file_name()
                                        .unwrap_or(path.as_os_str())
                                        .to_string_lossy();
                                    let label = if *directory {
                                        format!("[文件夹] {name}")
                                    } else {
                                        name.into_owned()
                                    };
                                    let selected = Path::new(&self.path) == path;
                                    let row = ui
                                        .add(egui::SelectableLabel::new(selected, label))
                                        .on_hover_text(path.to_string_lossy());
                                    if row.clicked() || row.double_clicked() {
                                        if *directory {
                                            folder = Some(path.clone());
                                        } else {
                                            self.path = path.to_string_lossy().into_owned();
                                            self.error = None;
                                            submit |= row.double_clicked();
                                        }
                                    }
                                }
                            },
                        );
                });
                if let Some(error) = &self.error {
                    ui.colored_label(palette.danger, error);
                }
                ui.separator();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    cancel |= ui.button("取消").clicked();
                    submit |= ui
                        .add_enabled(!busy, theme::primary_action("打开", palette))
                        .clicked();
                });
            });
        if cancel || !open {
            return (None, false);
        }
        if let Some(folder) = folder {
            self.set_directory(folder);
        }
        let path = if submit && !busy { self.submit() } else { None };
        let open = path.is_none();
        (path, open)
    }
}

fn is_session_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vnamodal"))
}
