//! Discover system/attached fonts and choose fallback runs using actual cmap coverage.
use super::*;
use skrifa::{attribute::Style, string::StringId};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path as FilePath, PathBuf},
    sync::Arc,
};
enum Source {
    File(PathBuf),
    Attached(Arc<[u8]>),
}
struct Face {
    source: Source,
    index: u32,
    coverage: Vec<u32>,
    name: String,
    weight: f32,
    variable: bool,
    score: u32,
    loaded: Option<Font>,
}
pub struct Catalog {
    faces: Vec<Face>,
    pub selected: Vec<String>,
}
impl Catalog {
    pub fn discover(attachments: &[(String, Vec<u8>)], override_font: Option<&FilePath>) -> Self {
        let mut this = Self {
            faces: vec![],
            selected: vec![],
        };
        for (name, data) in attachments {
            this.add(Arc::from(data.as_slice()), None, Some(name), true);
        }
        if let Some(path) = override_font {
            if let Ok(data) = std::fs::read(path) {
                this.add(Arc::from(data), Some(path), None, true);
            }
        }
        let mut roots = vec![];
        #[cfg(windows)]
        if let Some(windir) = std::env::var_os("WINDIR") {
            roots.push(PathBuf::from(windir).join("Fonts"));
        }
        #[cfg(not(windows))]
        {
            roots.extend([
                PathBuf::from("/usr/share/fonts"),
                PathBuf::from("/usr/local/share/fonts"),
            ]);
            if let Some(home) = std::env::var_os("HOME") {
                roots.push(PathBuf::from(home).join(".local/share/fonts"));
            }
        }
        let mut files = BTreeSet::new();
        for root in roots {
            discover(&root, &mut files);
        }
        for path in files {
            if std::fs::metadata(&path).is_ok_and(|m| m.len() <= 64 * 1024 * 1024) {
                if let Ok(data) = std::fs::read(&path) {
                    this.add(Arc::from(data), Some(&path), None, false);
                }
            }
        }
        this.faces.sort_by_key(|f| f.score);
        eprintln!(
            "rpv: {} faces de fonte descobertas pelo cmap",
            this.faces.len()
        );
        this
    }
    fn add(
        &mut self,
        data: Arc<[u8]>,
        file: Option<&FilePath>,
        attached_name: Option<&String>,
        priority: bool,
    ) {
        for index in 0..64 {
            let Ok(font) = FontRef::from_index(&data, index) else {
                break;
            };
            let name = font
                .localized_strings(StringId::FULL_NAME)
                .english_or_first()
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    attached_name
                        .cloned()
                        .unwrap_or_else(|| "Unnamed font".into())
                });
            let mut coverage: Vec<_> = font
                .charmap()
                .mappings()
                .filter(|(_, id)| id.to_u32() != 0)
                .map(|(cp, _)| cp)
                .collect();
            coverage.sort_unstable();
            coverage.dedup();
            let variable = font.axes().iter().any(|a| a.tag().to_string() == "wght");
            let weight = if variable {
                650.0
            } else {
                font.attributes().weight.value()
            };
            let lower = name.to_lowercase();
            let family = if lower.contains("noto sans") && !lower.contains("mono") {
                0
            } else if lower.contains("inter") {
                1
            } else if lower.contains("arial") {
                2
            } else if lower.contains("sans") {
                3
            } else {
                4
            };
            let style = if font.attributes().style == Style::Normal {
                0
            } else {
                500
            };
            let score = if priority {
                0
            } else {
                10000 + family * 1000 + style + (weight - 650.0).abs() as u32
            };
            let source = if let Some(path) = file {
                Source::File(path.into())
            } else {
                Source::Attached(data.clone())
            };
            self.faces.push(Face {
                source,
                index,
                coverage,
                name,
                weight,
                variable,
                score,
                loaded: None,
            });
        }
    }
    fn font_for(&self, c: char) -> Option<usize> {
        self.faces
            .iter()
            .position(|f| f.coverage.binary_search(&(c as u32)).is_ok())
    }
    pub fn pack(
        &mut self,
        text: &str,
        size: f32,
        width: u32,
        baseline: i32,
    ) -> Result<(Vec<u32>, u32)> {
        let mut quads = Vec::new();
        let mut used = BTreeSet::new();
        let mut maximum_width = 0;
        let lines: Vec<_> = text.lines().collect();
        for (row, line) in lines.iter().enumerate() {
            let mut runs: Vec<(usize, String)> = Vec::new();
            for c in line.chars() {
                let face = if c.is_whitespace() {
                    runs.last().map(|r| r.0).or_else(|| self.font_for(' '))
                } else {
                    self.font_for(c)
                }
                .ok_or_else(|| format!("no font for U+{:04X}", c as u32))?;
                if let Some(last) = runs.last_mut().filter(|r| r.0 == face) {
                    last.1.push(c);
                } else {
                    runs.push((face, c.to_string()));
                }
            }
            let mut line_quads = Vec::new();
            let mut x = 0;
            for (index, run) in runs {
                let face = &mut self.faces[index];
                if face.loaded.is_none() {
                    let data = match &face.source {
                        Source::File(path) => std::fs::read(path).map_err(|e| e.to_string())?,
                        Source::Attached(data) => data.to_vec(),
                    };
                    let mut font = Font::new_face(data, face.index)?;
                    if face.variable {
                        font.set_weight(650.0);
                    }
                    let description =
                        format!("{} · face {} · peso {}", face.name, face.index, face.weight);
                    eprintln!("rpv: legenda: {description}");
                    self.selected.push(description);
                    face.loaded = Some(font);
                }
                let layout = face.loaded.as_mut().unwrap().layout(&run, size)?;
                let y = baseline - (size * 1.4 * (lines.len() - 1 - row) as f32).ceil() as i32;
                for mut q in layout.quads {
                    q.x += x;
                    q.y += y;
                    line_quads.push((index, q));
                }
                x += layout.width as i32;
                used.insert(index);
            }
            maximum_width = maximum_width.max(x);
            for (index, mut q) in line_quads {
                q.x += (width as i32 - x) / 2;
                quads.push((index, q));
            }
        }
        let mut offsets = BTreeMap::new();
        let mut height = 0;
        for &index in &used {
            offsets.insert(index, height);
            height += self.faces[index].loaded.as_ref().unwrap().atlas.height;
        }
        if height > 4096 {
            return Err("combined glyph atlas exceeds 4096 rows".into());
        }
        let mut atlas = Atlas {
            width: 1024,
            height,
            alpha: vec![],
            x: 0,
            y: 0,
            row_height: 0,
        };
        for &index in &used {
            atlas
                .alpha
                .extend_from_slice(&self.faces[index].loaded.as_ref().unwrap().atlas.alpha);
        }
        let quads: Vec<_> = quads
            .into_iter()
            .map(|(index, mut q)| {
                q.atlas_y += offsets[&index];
                q
            })
            .collect();
        Ok((atlas.pack(&quads), maximum_width.max(0) as u32))
    }
}
fn discover(path: &FilePath, files: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            discover(&path, files);
        } else if path.extension().is_some_and(|e| {
            ["ttf", "otf", "ttc", "otc"]
                .contains(&e.to_string_lossy().to_ascii_lowercase().as_str())
        }) {
            files.insert(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn system_discovery_falls_back_by_cmap_for_japanese_and_arabic() {
        let mut catalog = Catalog::discover(&[], None);
        let (packed, width) = catalog.pack("字幕 مرحبا", 48.0, 1200, 80).unwrap();
        assert!(width > 100);
        assert!(packed[1] > 3);
        assert!(catalog.selected.len() >= 2, "{:?}", catalog.selected);
    }
}
