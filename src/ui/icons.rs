use std::fs::File;
use std::io::Read;
use std::path::Path;

use gtk::gio;
use gtk::glib::prelude::*;

use crate::core::tree::NodeKind;

pub const FOLDER_ICON_NAME: &str = "folder";
pub const FOLDER_SYMBOLIC_ICON_NAME: &str = "folder-symbolic";
pub const GENERIC_FILE_ICON_NAME: &str = "text-x-generic";
pub const GENERIC_FILE_SYMBOLIC_ICON_NAME: &str = "text-x-generic-symbolic";
pub const MISSING_ICON_NAME: &str = "image-missing";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconCandidates {
    pub primary: String,
    pub fallbacks: Vec<String>,
}

impl IconCandidates {
    pub fn new(primary: impl Into<String>, fallbacks: impl IntoIterator<Item = String>) -> Self {
        Self {
            primary: primary.into(),
            fallbacks: fallbacks.into_iter().collect(),
        }
    }

    pub fn ordered(&self) -> Vec<&str> {
        let mut names = Vec::with_capacity(self.fallbacks.len() + 1);
        names.push(self.primary.as_str());
        names.extend(self.fallbacks.iter().map(String::as_str));
        names
    }
}

pub fn content_type_for_path(relative_path: &str) -> String {
    gio::content_type_guess(Some(Path::new(relative_path)), &[])
        .0
        .to_string()
}

pub fn content_type_for_file(path: &Path) -> String {
    let mut header = [0u8; 4096];
    let data = File::open(path)
        .and_then(|mut file| file.read(&mut header))
        .map(|length| &header[..length])
        .unwrap_or(&[]);
    gio::content_type_guess(Some(path), data).0.to_string()
}

pub fn content_type_description_for_file(path: &Path) -> Option<String> {
    let content_type = content_type_for_file(path);
    if content_type.is_empty() || gio::content_type_is_unknown(&content_type) {
        return None;
    }
    let description = gio::content_type_get_description(&content_type);
    if description.is_empty() {
        None
    } else {
        Some(description.to_string())
    }
}

pub fn is_image_path(relative_path: &str) -> bool {
    if content_type_for_path(relative_path).starts_with("image/") {
        return true;
    }
    let Some(name) = Path::new(relative_path)
        .file_name()
        .and_then(|name| name.to_str())
    else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".tif", ".tiff", ".ico", ".svg", ".avif",
        ".heic", ".heif", ".ppm", ".pgm", ".pbm", ".pnm", ".tga", ".qoi",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

pub fn content_type_description_for_path(relative_path: &str) -> Option<String> {
    let content_type = content_type_for_path(relative_path);
    if content_type.is_empty() || gio::content_type_is_unknown(&content_type) {
        return None;
    }
    let description = gio::content_type_get_description(&content_type);
    if description.is_empty() {
        None
    } else {
        Some(description.to_string())
    }
}

pub fn symbolic_variant(icon_name: &str) -> String {
    if icon_name.ends_with("-symbolic") {
        icon_name.to_string()
    } else {
        format!("{icon_name}-symbolic")
    }
}

pub fn content_type_icon_names(content_type: &str) -> Vec<String> {
    if content_type.is_empty() {
        return Vec::new();
    }
    let icon = gio::content_type_get_icon(content_type);
    if let Ok(themed) = icon.downcast::<gio::ThemedIcon>() {
        let mut names: Vec<String> = themed
            .names()
            .into_iter()
            .map(|name| name.to_string())
            .filter(|name| !name.is_empty())
            .collect();
        let mut unique = Vec::with_capacity(names.len());
        for name in names.drain(..) {
            if !unique.contains(&name) {
                unique.push(name);
            }
        }
        return unique;
    }
    Vec::new()
}

pub fn node_icon_candidates(kind: NodeKind, relative_path: &str) -> IconCandidates {
    match kind {
        NodeKind::Folder => IconCandidates::new(
            FOLDER_ICON_NAME,
            vec![FOLDER_SYMBOLIC_ICON_NAME.to_string()],
        ),
        NodeKind::File => {
            let content_type = content_type_for_path(relative_path);
            let mut names = content_type_icon_names(&content_type);
            if names.is_empty() {
                names.push(GENERIC_FILE_ICON_NAME.to_string());
            }
            let primary = names.remove(0);
            let mut fallbacks = names;
            let symbolic = symbolic_variant(&primary);
            for candidate in [
                symbolic,
                GENERIC_FILE_ICON_NAME.to_string(),
                GENERIC_FILE_SYMBOLIC_ICON_NAME.to_string(),
            ] {
                if candidate != primary && !fallbacks.contains(&candidate) {
                    fallbacks.push(candidate);
                }
            }
            IconCandidates { primary, fallbacks }
        }
    }
}

fn lookup_candidates(
    theme: &gtk::IconTheme,
    candidates: &IconCandidates,
    size: i32,
    scale: i32,
) -> gtk::IconPaintable {
    let ordered = candidates.ordered();
    for (index, name) in ordered.iter().enumerate() {
        if !theme.has_icon(name) {
            continue;
        }
        let fallbacks: Vec<&str> = ordered.iter().skip(index + 1).copied().collect();
        return theme.lookup_icon(
            name,
            &fallbacks,
            size,
            scale,
            gtk::TextDirection::None,
            gtk::IconLookupFlags::empty(),
        );
    }
    theme.lookup_icon(
        MISSING_ICON_NAME,
        &[GENERIC_FILE_ICON_NAME, GENERIC_FILE_SYMBOLIC_ICON_NAME],
        size,
        scale,
        gtk::TextDirection::None,
        gtk::IconLookupFlags::empty(),
    )
}

pub fn lookup_node_icon(
    theme: &gtk::IconTheme,
    kind: NodeKind,
    relative_path: &str,
    size: i32,
    scale: i32,
) -> gtk::IconPaintable {
    let candidates = node_icon_candidates(kind, relative_path);
    lookup_candidates(theme, &candidates, size, scale)
}

pub fn lookup_symbolic_icon(
    theme: &gtk::IconTheme,
    icon_name: &str,
    fallbacks: &[&str],
    size: i32,
    scale: i32,
) -> gtk::IconPaintable {
    theme.lookup_icon(
        icon_name,
        fallbacks,
        size,
        scale,
        gtk::TextDirection::None,
        gtk::IconLookupFlags::empty(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_and_generic_file_candidates_prefer_full_color_then_symbolic() {
        let folder = node_icon_candidates(NodeKind::Folder, "folder");
        assert_eq!(folder.primary, FOLDER_ICON_NAME);
        assert_eq!(
            folder.fallbacks,
            vec![FOLDER_SYMBOLIC_ICON_NAME.to_string()]
        );

        let text = node_icon_candidates(NodeKind::File, "notes.txt");
        assert_eq!(
            text.ordered().last(),
            Some(&GENERIC_FILE_SYMBOLIC_ICON_NAME)
        );
        assert!(text.ordered().contains(&GENERIC_FILE_ICON_NAME));
        assert!(!text.primary.ends_with("-symbolic"));
    }

    #[test]
    fn symbolic_variant_is_idempotent() {
        assert_eq!(symbolic_variant("folder"), "folder-symbolic");
        assert_eq!(symbolic_variant("folder-symbolic"), "folder-symbolic");
    }
}
