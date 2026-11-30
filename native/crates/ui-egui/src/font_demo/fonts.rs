use egui::{FontData, FontDefinitions, FontFamily};
use std::path::Path;

#[derive(Clone, Copy)]
pub(super) enum Choice {
    YaHeiUi,
    Song,
    Hei,
    DengXian,
    Tahoma,
    Arial,
    Verdana,
    AllYaHeiUi,
}

#[derive(Clone, Copy)]
struct Face {
    regular: &'static [&'static str],
    bold: &'static [&'static str],
    index: u32,
}

const SEGOE: Face = Face {
    regular: &["segoeui.ttf"],
    bold: &["segoeuib.ttf"],
    index: 0,
};
const YAHEI: Face = Face {
    regular: &["msyh.ttc", "msyh.ttf"],
    bold: &["msyhbd.ttc", "msyhbd.ttf"],
    index: 0,
};
const YAHEI_UI: Face = Face {
    regular: &["msyh.ttc"],
    bold: &["msyhbd.ttc"],
    index: 1,
};

impl Choice {
    fn faces(self) -> (Face, Option<Face>) {
        match self {
            Self::YaHeiUi => (SEGOE, Some(YAHEI_UI)),
            Self::Song => (
                SEGOE,
                Some(Face {
                    regular: &["simsun.ttc"],
                    bold: &[],
                    index: 0,
                }),
            ),
            Self::Hei => (
                SEGOE,
                Some(Face {
                    regular: &["simhei.ttf"],
                    bold: &[],
                    index: 0,
                }),
            ),
            Self::DengXian => (
                SEGOE,
                Some(Face {
                    regular: &["Deng.ttf"],
                    bold: &["Dengb.ttf"],
                    index: 0,
                }),
            ),
            Self::Tahoma => (
                Face {
                    regular: &["tahoma.ttf"],
                    bold: &["tahomabd.ttf"],
                    index: 0,
                },
                Some(YAHEI),
            ),
            Self::Arial => (
                Face {
                    regular: &["arial.ttf"],
                    bold: &["arialbd.ttf"],
                    index: 0,
                },
                Some(YAHEI),
            ),
            Self::Verdana => (
                Face {
                    regular: &["verdana.ttf"],
                    bold: &["verdanab.ttf"],
                    index: 0,
                },
                Some(YAHEI),
            ),
            Self::AllYaHeiUi => (YAHEI_UI, None),
        }
    }

    pub(super) fn definitions(self) -> Option<FontDefinitions> {
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let directory = Path::new(&windows).join("Fonts");
        let (latin, chinese) = self.faces();
        let mut definitions = FontDefinitions::default();
        let mut regular = Vec::new();
        let mut bold = Vec::new();
        for (name, face) in [("latin", Some(latin)), ("chinese", chinese)] {
            let Some(face) = face else { continue };
            let regular_name = format!("{name}-regular");
            definitions.font_data.insert(
                regular_name.clone(),
                find_face(&directory, face.regular, face.index)?,
            );
            regular.push(regular_name.clone());
            if let Some(data) = find_face(&directory, face.bold, face.index) {
                let bold_name = format!("{name}-bold");
                definitions.font_data.insert(bold_name.clone(), data);
                bold.push(bold_name);
            } else {
                bold.push(regular_name);
            }
        }
        let fallback = definitions
            .families
            .entry(FontFamily::Proportional)
            .or_default();
        regular.append(fallback);
        bold.extend(regular.iter().cloned());
        *fallback = regular;
        definitions.families.insert(bold_family(), bold);
        Some(definitions)
    }
}

pub(super) fn bold_family() -> FontFamily {
    FontFamily::Name("font-demo-bold".into())
}

fn find_face(directory: &Path, names: &[&str], index: u32) -> Option<FontData> {
    names.iter().find_map(|filename| {
        let bytes = std::fs::read(directory.join(filename)).ok()?;
        ttf_parser::Face::parse(&bytes, index).ok()?;
        let mut font = FontData::from_owned(bytes);
        font.index = index;
        Some(font)
    })
}
