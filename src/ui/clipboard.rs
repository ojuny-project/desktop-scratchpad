use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gtk::gdk;
use gtk::gdk::prelude::*;
use gtk::gio;
use gtk::glib;

pub const URI_LIST_MIME: &str = "text/uri-list";
pub const INTERNAL_TOKEN_MIME: &str = "application/x-desktop-scratchpad-token";

static TOKEN_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardMode {
    Copy,
    Cut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InternalClipboard {
    pub token: String,
    pub mode: ClipboardMode,
    pub relative_paths: Vec<String>,
}

impl InternalClipboard {
    pub fn new(mode: ClipboardMode, relative_paths: Vec<String>) -> Self {
        Self {
            token: next_token(),
            mode,
            relative_paths,
        }
    }
}

pub fn next_token() -> String {
    let counter = TOKEN_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("desktop-scratchpad:{}:{}", std::process::id(), counter)
}

pub fn format_uri_list(uris: &[String]) -> String {
    if uris.is_empty() {
        return String::new();
    }
    let mut text = uris.join("\r\n");
    text.push_str("\r\n");
    text
}

pub fn parse_uri_list(text: &str) -> Vec<String> {
    text.lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

pub fn paths_from_uri_list(text: &str) -> Vec<PathBuf> {
    parse_uri_list(text)
        .into_iter()
        .filter_map(|uri| gio::File::for_uri(&uri).path())
        .collect()
}

pub fn uris_to_paths(uris: &[String]) -> Vec<PathBuf> {
    uris.iter()
        .filter_map(|uri| gio::File::for_uri(uri).path())
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardCandidates {
    pub internal_token: Option<String>,
    pub uri_list_uris: Vec<String>,
    pub file_list_paths: Vec<PathBuf>,
    pub image_png: Option<Vec<u8>>,
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardResolution {
    Internal {
        mode: ClipboardMode,
        relative_paths: Vec<String>,
    },
    ExternalFiles(Vec<PathBuf>),
    Image(Vec<u8>),
    Text(String),
    Unsupported,
}

pub fn resolve_candidates(
    candidates: &ClipboardCandidates,
    internal: Option<&InternalClipboard>,
    workspace_root: &Path,
) -> ClipboardResolution {
    let uri_paths = uris_to_paths(&candidates.uri_list_uris);
    if let Some(internal) = internal {
        if candidates.internal_token.as_deref() == Some(internal.token.as_str()) {
            let expected: Vec<PathBuf> = internal
                .relative_paths
                .iter()
                .map(|relative| workspace_root.join(relative))
                .collect();
            if uri_paths == expected && !expected.is_empty() {
                return ClipboardResolution::Internal {
                    mode: internal.mode,
                    relative_paths: internal.relative_paths.clone(),
                };
            }
        }
    }
    if !uri_paths.is_empty() {
        return ClipboardResolution::ExternalFiles(uri_paths);
    }
    if !candidates.file_list_paths.is_empty() {
        return ClipboardResolution::ExternalFiles(candidates.file_list_paths.clone());
    }
    if let Some(image) = candidates.image_png.as_ref() {
        if !image.is_empty() {
            return ClipboardResolution::Image(image.clone());
        }
    }
    if let Some(text) = candidates.text.as_ref() {
        if !text.is_empty() {
            return ClipboardResolution::Text(text.clone());
        }
    }
    ClipboardResolution::Unsupported
}

fn provider_for_mime(mime: &str, bytes: &[u8]) -> gdk::ContentProvider {
    gdk::ContentProvider::for_bytes(mime, &glib::Bytes::from_owned(bytes.to_vec()))
}

pub fn write_internal_files(
    clipboard: &gdk::Clipboard,
    internal: &InternalClipboard,
    uris: &[String],
) -> Result<(), String> {
    let uri_list = format_uri_list(uris);
    let uri_provider = provider_for_mime(URI_LIST_MIME, uri_list.as_bytes());
    let token_provider = provider_for_mime(INTERNAL_TOKEN_MIME, internal.token.as_bytes());
    let provider = gdk::ContentProvider::new_union(&[uri_provider, token_provider]);
    clipboard
        .set_content(Some(&provider))
        .map_err(|error| error.to_string())
}

pub fn write_uri_list(clipboard: &gdk::Clipboard, uris: &[String]) -> Result<(), String> {
    let uri_list = format_uri_list(uris);
    let provider = provider_for_mime(URI_LIST_MIME, uri_list.as_bytes());
    clipboard
        .set_content(Some(&provider))
        .map_err(|error| error.to_string())
}

pub fn clear_clipboard(clipboard: &gdk::Clipboard) {
    let _ = clipboard.set_content(gdk::ContentProvider::NONE);
}

type ClipboardResultCallback = Box<dyn FnOnce(ClipboardResolution)>;
type BytesCallback = Box<dyn FnOnce(Option<Vec<u8>>)>;

struct ReadContext {
    clipboard: gdk::Clipboard,
    workspace_root: PathBuf,
    internal: Option<InternalClipboard>,
    candidates: RefCell<ClipboardCandidates>,
    on_result: RefCell<Option<ClipboardResultCallback>>,
}

pub fn read_clipboard(
    clipboard: gdk::Clipboard,
    workspace_root: PathBuf,
    internal: Option<InternalClipboard>,
    on_result: impl FnOnce(ClipboardResolution) + 'static,
) {
    let context = Rc::new(ReadContext {
        clipboard: clipboard.clone(),
        workspace_root,
        internal,
        candidates: RefCell::new(ClipboardCandidates::default()),
        on_result: RefCell::new(Some(Box::new(on_result))),
    });
    let token_context = context.clone();
    read_mime_bytes(clipboard, INTERNAL_TOKEN_MIME, move |bytes| {
        let token = bytes
            .and_then(|raw| String::from_utf8(raw).ok())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        token_context.candidates.borrow_mut().internal_token = token;
        let uri_context = token_context.clone();
        let clipboard = token_context.clipboard.clone();
        read_mime_bytes(clipboard, URI_LIST_MIME, move |bytes| {
            let uris = bytes
                .and_then(|raw| String::from_utf8(raw).ok())
                .map(|text| parse_uri_list(&text))
                .unwrap_or_default();
            uri_context.candidates.borrow_mut().uri_list_uris = uris;
            step_file_list(uri_context);
        });
    });
}

fn read_mime_bytes(
    clipboard: gdk::Clipboard,
    mime: &'static str,
    callback: impl FnOnce(Option<Vec<u8>>) + 'static,
) {
    clipboard.read_async(
        &[mime],
        glib::Priority::DEFAULT,
        None::<&gio::Cancellable>,
        move |result| match result {
            Ok((stream, _)) => read_stream_all(stream, callback),
            Err(_) => callback(None),
        },
    );
}

struct StreamState {
    stream: gio::InputStream,
    buffer: RefCell<Vec<u8>>,
    callback: RefCell<Option<BytesCallback>>,
}

fn read_stream_all(stream: gio::InputStream, callback: impl FnOnce(Option<Vec<u8>>) + 'static) {
    let state = Rc::new(StreamState {
        stream,
        buffer: RefCell::new(Vec::new()),
        callback: RefCell::new(Some(Box::new(callback))),
    });
    read_stream_step(state);
}

fn read_stream_step(state: Rc<StreamState>) {
    let next = state.clone();
    state.stream.read_bytes_async(
        64 * 1024,
        glib::Priority::DEFAULT,
        None::<&gio::Cancellable>,
        move |result| match result {
            Ok(bytes) => {
                let slice: &[u8] = bytes.as_ref();
                if slice.is_empty() {
                    if let Some(callback) = next.callback.borrow_mut().take() {
                        callback(Some(next.buffer.borrow().clone()));
                    }
                } else {
                    next.buffer.borrow_mut().extend_from_slice(slice);
                    read_stream_step(next);
                }
            }
            Err(_) => {
                if let Some(callback) = next.callback.borrow_mut().take() {
                    callback(None);
                }
            }
        },
    );
}

fn step_file_list(context: Rc<ReadContext>) {
    let clipboard = context.clipboard.clone();
    let next = context.clone();
    clipboard.read_value_async(
        gdk::FileList::static_type(),
        glib::Priority::DEFAULT,
        None::<&gio::Cancellable>,
        move |result| {
            if let Ok(value) = result {
                if let Ok(list) = value.get::<gdk::FileList>() {
                    let paths = list
                        .files()
                        .into_iter()
                        .filter_map(|file| file.path())
                        .collect::<Vec<_>>();
                    next.candidates.borrow_mut().file_list_paths = paths;
                }
            }
            step_texture(next);
        },
    );
}

fn step_texture(context: Rc<ReadContext>) {
    let clipboard = context.clipboard.clone();
    let next = context.clone();
    clipboard.read_texture_async(None::<&gio::Cancellable>, move |result| {
        if let Ok(Some(texture)) = result {
            let png = texture.save_to_png_bytes();
            let bytes: &[u8] = png.as_ref();
            if !bytes.is_empty() {
                next.candidates.borrow_mut().image_png = Some(bytes.to_vec());
            }
        }
        step_text(next);
    });
}

fn step_text(context: Rc<ReadContext>) {
    let clipboard = context.clipboard.clone();
    let next = context.clone();
    clipboard.read_text_async(None::<&gio::Cancellable>, move |result| {
        if let Ok(Some(text)) = result {
            next.candidates.borrow_mut().text = Some(text.to_string());
        }
        let candidates = next.candidates.borrow().clone();
        let resolution =
            resolve_candidates(&candidates, next.internal.as_ref(), &next.workspace_root);
        if let Some(callback) = next.on_result.borrow_mut().take() {
            callback(resolution);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> PathBuf {
        PathBuf::from("/workspace")
    }

    fn internal(mode: ClipboardMode, paths: &[&str]) -> InternalClipboard {
        InternalClipboard {
            token: "token-1".to_string(),
            mode,
            relative_paths: paths.iter().map(|path| path.to_string()).collect(),
        }
    }

    #[test]
    fn uri_list_parser_skips_comments_and_blank_lines() {
        let text = "# comment\r\nfile:///tmp/a.txt\r\n\r\nfile:///tmp/b%20c.txt\r\n";
        assert_eq!(
            parse_uri_list(text),
            vec![
                "file:///tmp/a.txt".to_string(),
                "file:///tmp/b%20c.txt".to_string()
            ]
        );
        assert_eq!(
            format_uri_list(&["file:///a".to_string(), "file:///b".to_string()]),
            "file:///a\r\nfile:///b\r\n"
        );
        assert!(format_uri_list(&[]).is_empty());
    }

    #[test]
    fn resolution_prefers_matching_internal_then_files_then_image_then_text() {
        let root = temp_root();
        let internal_payload = internal(ClipboardMode::Copy, &["report.pdf"]);
        let candidates = ClipboardCandidates {
            internal_token: Some("token-1".to_string()),
            uri_list_uris: vec!["file:///workspace/report.pdf".to_string()],
            file_list_paths: vec![PathBuf::from("/external/other.pdf")],
            image_png: Some(vec![1, 2, 3]),
            text: Some("hello".to_string()),
        };
        assert_eq!(
            resolve_candidates(&candidates, Some(&internal_payload), &root),
            ClipboardResolution::Internal {
                mode: ClipboardMode::Copy,
                relative_paths: vec!["report.pdf".to_string()],
            }
        );

        let stale_token = ClipboardCandidates {
            internal_token: Some("different".to_string()),
            uri_list_uris: vec![
                "file:///workspace/report.pdf".to_string(),
                "file:///tmp/extra.txt".to_string(),
            ],
            image_png: Some(vec![9]),
            text: Some("ignored".to_string()),
            ..ClipboardCandidates::default()
        };
        assert_eq!(
            resolve_candidates(&stale_token, Some(&internal_payload), &root),
            ClipboardResolution::ExternalFiles(vec![
                PathBuf::from("/workspace/report.pdf"),
                PathBuf::from("/tmp/extra.txt"),
            ])
        );

        let files_and_image = ClipboardCandidates {
            file_list_paths: vec![PathBuf::from("/tmp/list.txt")],
            image_png: Some(vec![4]),
            text: Some("text".to_string()),
            ..ClipboardCandidates::default()
        };
        assert_eq!(
            resolve_candidates(&files_and_image, None, &root),
            ClipboardResolution::ExternalFiles(vec![PathBuf::from("/tmp/list.txt")])
        );

        let image_and_text = ClipboardCandidates {
            image_png: Some(vec![7, 8]),
            text: Some("text".to_string()),
            ..ClipboardCandidates::default()
        };
        assert_eq!(
            resolve_candidates(&image_and_text, None, &root),
            ClipboardResolution::Image(vec![7, 8])
        );

        let text_only = ClipboardCandidates {
            text: Some("hello world\n".to_string()),
            ..ClipboardCandidates::default()
        };
        assert_eq!(
            resolve_candidates(&text_only, None, &root),
            ClipboardResolution::Text("hello world\n".to_string())
        );

        let empty = ClipboardCandidates {
            text: Some(String::new()),
            ..ClipboardCandidates::default()
        };
        assert_eq!(
            resolve_candidates(&empty, None, &root),
            ClipboardResolution::Unsupported
        );
    }

    #[test]
    fn internal_token_requires_matching_uri_list_payload() {
        let root = temp_root();
        let payload = internal(ClipboardMode::Cut, &["a.txt"]);
        let mismatched = ClipboardCandidates {
            internal_token: Some("token-1".to_string()),
            uri_list_uris: vec!["file:///workspace/b.txt".to_string()],
            ..ClipboardCandidates::default()
        };
        assert_eq!(
            resolve_candidates(&mismatched, Some(&payload), &root),
            ClipboardResolution::ExternalFiles(vec![PathBuf::from("/workspace/b.txt")])
        );
        let matching = ClipboardCandidates {
            internal_token: Some("token-1".to_string()),
            uri_list_uris: vec!["file:///workspace/a.txt".to_string()],
            ..ClipboardCandidates::default()
        };
        assert_eq!(
            resolve_candidates(&matching, Some(&payload), &root),
            ClipboardResolution::Internal {
                mode: ClipboardMode::Cut,
                relative_paths: vec!["a.txt".to_string()],
            }
        );
    }
}
