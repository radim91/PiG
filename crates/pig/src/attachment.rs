//! Attachments: files the user adds to a prompt.
//!
//! Plain Rust so classification, encoding and size rules are unit tested
//! without a display server (AGENTS.md § Testing).
//!
//! What the protocol allows, measured against pi 1.6.1:
//!
//! - `prompt` / `steer` / `follow_up` carry `message` plus an `images` array of
//!   base64 `ImageContent`. That is the **only** structured attachment channel.
//! - RPC explicitly rejects `@file` arguments, so the CLI's file-attachment
//!   syntax is unavailable.
//! - A text-only model **silently accepts** images and answers normally, with
//!   no error anywhere in the stream. PiG therefore checks the model's declared
//!   `input` capability itself; 10 of the 28 models configured on a test
//!   machine were text-only, so this is not a corner case.
//!
//! Consequently a non-image file cannot be "attached" at all. It is inlined
//! into the message text as a fenced block, which is what the agent can
//! actually read. Large or binary files are referenced by path instead, so the
//! agent can open them with its own tools rather than having megabytes pasted
//! into the context.

use std::path::{Path, PathBuf};

use pi_client::rpc::ImageAttachment;

/// Largest file inlined as text. Beyond this the path is referenced instead:
/// pasting a huge file into the prompt wastes context the agent could spend
/// reading only the part it needs.
pub const MAX_INLINE_BYTES: u64 = 128 * 1024;

/// Largest image sent to the model. Providers reject oversized images, and a
/// base64 payload is ~4/3 of the file.
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024;

/// How an attachment will reach the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentKind {
    /// Sent in the `images` array. Needs a vision-capable model.
    Image { mime_type: String },
    /// Inlined into the message as a fenced code block.
    Text,
    /// Text pasted into the composer rather than read from a file.
    ///
    /// Inlined like [`AttachmentKind::Text`], but it has no path to name, so
    /// it must not be described to the model as a file that exists on disk.
    Pasted,
    /// Mentioned by path only: too large, or not decodable as text.
    Reference { reason: ReferenceReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceReason {
    TooLarge,
    Binary,
}

/// A file the user attached.
#[derive(Debug, Clone, PartialEq)]
pub struct Attachment {
    pub path: PathBuf,
    pub size: u64,
    pub kind: AttachmentKind,
    /// Decoded text, for [`AttachmentKind::Text`].
    contents: Option<String>,
    /// Base64 payload, for [`AttachmentKind::Image`].
    data: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum AttachError {
    #[error("cannot read {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} is {size} bytes; the limit for images is {MAX_IMAGE_BYTES}")]
    ImageTooLarge { path: PathBuf, size: u64 },
    #[error("{path} is a directory")]
    IsDirectory { path: PathBuf },
}

impl Attachment {
    /// Read and classify a file.
    pub fn load(path: &Path) -> Result<Self, AttachError> {
        let meta = std::fs::metadata(path).map_err(|source| AttachError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if meta.is_dir() {
            return Err(AttachError::IsDirectory {
                path: path.to_path_buf(),
            });
        }
        let size = meta.len();

        let bytes = std::fs::read(path).map_err(|source| AttachError::Io {
            path: path.to_path_buf(),
            source,
        })?;

        if let Some(mime_type) = image_mime_type(path, &bytes) {
            if size > MAX_IMAGE_BYTES {
                return Err(AttachError::ImageTooLarge {
                    path: path.to_path_buf(),
                    size,
                });
            }
            return Ok(Self {
                path: path.to_path_buf(),
                size,
                kind: AttachmentKind::Image { mime_type },
                contents: None,
                data: Some(base64_encode(&bytes)),
            });
        }

        // Too large to inline: the agent can read it with its own tools, which
        // lets it fetch only the part it needs.
        if size > MAX_INLINE_BYTES {
            return Ok(Self {
                path: path.to_path_buf(),
                size,
                kind: AttachmentKind::Reference {
                    reason: ReferenceReason::TooLarge,
                },
                contents: None,
                data: None,
            });
        }

        match String::from_utf8(bytes) {
            Ok(text) => Ok(Self {
                path: path.to_path_buf(),
                size,
                kind: AttachmentKind::Text,
                contents: Some(text),
                data: None,
            }),
            // Not text: inlining bytes would be noise, so reference it.
            Err(_) => Ok(Self {
                path: path.to_path_buf(),
                size,
                kind: AttachmentKind::Reference {
                    reason: ReferenceReason::Binary,
                },
                contents: None,
                data: None,
            }),
        }
    }

    /// Stage pasted text as an attachment instead of composer content.
    ///
    /// A wall of text in the entry is unreadable and uneditable: the message
    /// being written scrolls out of sight above it, and there is no way to
    /// see what else is in there without scrolling a one-line input. Staged
    /// as a chip it is out of the way, visibly present, and removable — and
    /// it reaches the model exactly as it would have done inline.
    pub fn from_pasted_text(index: usize, text: &str) -> Self {
        Self {
            // Numbered rather than named: two pastes in one message are
            // ordinary, and the model is told which is which.
            path: PathBuf::from(format!("pasted-{index}")),
            size: text.len() as u64,
            kind: AttachmentKind::Pasted,
            contents: Some(text.to_string()),
            data: None,
        }
    }

    /// Characters in a pasted attachment, for the chip's label.
    pub fn text_length(&self) -> usize {
        self.contents
            .as_deref()
            .map(str::chars)
            .map(Iterator::count)
            .unwrap_or(0)
    }

    /// Lines in a pasted attachment, for the chip's label.
    pub fn text_lines(&self) -> usize {
        self.contents
            .as_deref()
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }

    /// The image's bytes, for drawing a thumbnail.
    pub fn image_bytes(&self) -> Option<Vec<u8>> {
        if !self.is_image() {
            return None;
        }
        base64_decode(self.data.as_deref()?)
    }

    pub fn is_pasted(&self) -> bool {
        matches!(self.kind, AttachmentKind::Pasted)
    }

    /// The opening of a pasted block, for the chip's tooltip.
    ///
    /// Hovering is the only way to tell two pastes apart once they are no
    /// longer in the entry, so the chip has to be able to show what is in
    /// one. Cut on a character boundary, since this text is arbitrary.
    pub fn preview(&self, chars: usize) -> String {
        let text = self.contents.as_deref().unwrap_or_default();
        let head: String = text.chars().take(chars).collect();
        if text.chars().count() > chars {
            format!("{head}\u{2026}")
        } else {
            head
        }
    }

    /// Build an image attachment from raw bytes, e.g. a clipboard paste that
    /// never touched the filesystem.
    pub fn from_image_bytes(
        name: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> Result<Self, AttachError> {
        let size = bytes.len() as u64;
        if size > MAX_IMAGE_BYTES {
            return Err(AttachError::ImageTooLarge {
                path: PathBuf::from(name),
                size,
            });
        }
        Ok(Self {
            path: PathBuf::from(name),
            size,
            kind: AttachmentKind::Image {
                mime_type: mime_type.to_string(),
            },
            contents: None,
            data: Some(base64_encode(bytes)),
        })
    }

    pub fn is_image(&self) -> bool {
        matches!(self.kind, AttachmentKind::Image { .. })
    }

    /// File name for display.
    pub fn display_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned())
    }

    /// The `images` entry for this attachment, if it is one.
    pub fn as_image(&self) -> Option<ImageAttachment> {
        match &self.kind {
            AttachmentKind::Image { mime_type } => Some(ImageAttachment::new(
                self.data.clone().unwrap_or_default(),
                mime_type.clone(),
            )),
            _ => None,
        }
    }

    /// The text this attachment contributes to the message body.
    ///
    /// Images contribute nothing here: they travel in `images`.
    pub fn as_message_text(&self) -> Option<String> {
        match &self.kind {
            AttachmentKind::Image { .. } => None,
            AttachmentKind::Text => {
                let contents = self.contents.as_deref().unwrap_or_default();
                let fence = fence_for(contents);
                Some(format!(
                    "Attached file `{}`:\n\n{fence}{}\n{}\n{fence}",
                    self.path.display(),
                    language_hint(&self.path),
                    contents.trim_end()
                ))
            }
            AttachmentKind::Pasted => {
                let contents = self.contents.as_deref().unwrap_or_default();
                let fence = fence_for(contents);
                // "Pasted text", not "attached file": there is no such file,
                // and an agent told otherwise will try to read it.
                Some(format!(
                    "Pasted text ({}):\n\n{fence}\n{}\n{fence}",
                    self.path.display(),
                    contents.trim_end()
                ))
            }
            AttachmentKind::Reference { reason } => {
                let why = match reason {
                    ReferenceReason::TooLarge => {
                        format!("{} bytes, too large to inline", self.size)
                    }
                    ReferenceReason::Binary => "binary".to_string(),
                };
                Some(format!(
                    "Attached file (not inlined \u{2014} {why}): `{}`",
                    self.path.display()
                ))
            }
        }
    }
}

/// What a staged paste's chip says.
///
/// Characters and lines rather than bytes: that is what the user is deciding
/// about ("is this the log or the stack trace?"), and it is the same pair the
/// transcript's fold summary uses.
pub fn pasted_label(chars: usize, lines: usize) -> String {
    if lines > 1 {
        format!("Pasted text \u{b7} {chars} chars, {lines} lines")
    } else {
        format!("Pasted text \u{b7} {chars} chars")
    }
}

/// A prompt plus its attachments, ready to send.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ComposedPrompt {
    pub message: String,
    pub images: Vec<ImageAttachment>,
}

/// Combine typed text with attachments into one prompt.
///
/// `accepts_images` is the model's declared capability. When false, images are
/// **not** sent: a text-only model silently accepts and ignores them, so
/// sending anyway would drop the attachment with no feedback. They are named in
/// the text instead, and reported through `dropped_images`.
pub fn compose(
    text: &str,
    attachments: &[Attachment],
    accepts_images: bool,
) -> (ComposedPrompt, Vec<String>) {
    let mut parts: Vec<String> = Vec::new();
    let mut images = Vec::new();
    let mut dropped = Vec::new();

    let text = text.trim();
    if !text.is_empty() {
        parts.push(text.to_string());
    }

    for attachment in attachments {
        if attachment.is_image() {
            if accepts_images {
                if let Some(image) = attachment.as_image() {
                    images.push(image);
                }
            } else {
                dropped.push(attachment.display_name());
                parts.push(format!(
                    "Attached image (this model cannot read images): `{}`",
                    attachment.path.display()
                ));
            }
            continue;
        }
        if let Some(body) = attachment.as_message_text() {
            parts.push(body);
        }
    }

    (
        ComposedPrompt {
            message: parts.join("\n\n"),
            images,
        },
        dropped,
    )
}

/// Detect an image by magic bytes, falling back to the extension.
///
/// Content first: a mislabelled `.txt` that is really a PNG should still be
/// sent as an image, and a `.png` that is not one must not be.
fn image_mime_type(path: &Path, bytes: &[u8]) -> Option<String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png".into());
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg".into());
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif".into());
    }
    if bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp".into());
    }
    if bytes.starts_with(b"BM") {
        return Some("image/bmp".into());
    }

    // Empty or truncated files have no magic; trust the extension only then.
    if !bytes.is_empty() {
        return None;
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("png") => Some("image/png".into()),
        Some("jpg" | "jpeg") => Some("image/jpeg".into()),
        Some("gif") => Some("image/gif".into()),
        Some("webp") => Some("image/webp".into()),
        Some("bmp") => Some("image/bmp".into()),
        _ => None,
    }
}

/// A fence long enough to survive backticks inside the content.
fn fence_for(contents: &str) -> String {
    let longest = contents
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    "`".repeat(longest.max(2) + 1)
}

/// Syntax hint from the file extension, for readability only.
fn language_hint(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// Decode what [`base64_encode`] produced.
///
/// Exists so the staged image can be drawn as a thumbnail: the bytes are
/// already in the attachment, and keeping a second raw copy beside the
/// base64 one would double the memory of every pasted screenshot for the
/// sake of a 32px preview.
///
/// Returns `None` on anything that is not standard base64 — the only
/// producer is `base64_encode`, so a failure means the attachment is
/// corrupt, and drawing nothing is better than drawing garbage.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }

    let bytes = text.as_bytes();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let padding = chunk.iter().filter(|c| **c == b'=').count();
        if padding > 2 {
            return None;
        }
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            let v = if *c == b'=' { 0 } else { value(*c)? };
            n |= v << (18 - 6 * i);
        }
        out.push((n >> 16) as u8);
        if padding < 2 {
            out.push((n >> 8) as u8);
        }
        if padding < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

/// Standard base64, no line breaks.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real 2x2 red PNG, the same bytes used to verify image prompts against
    /// a live model.
    fn png_bytes() -> Vec<u8> {
        fn chunk(tag: &[u8], data: &[u8]) -> Vec<u8> {
            let mut body = tag.to_vec();
            body.extend_from_slice(data);
            let mut out = (data.len() as u32).to_be_bytes().to_vec();
            out.extend_from_slice(&body);
            out.extend_from_slice(&crc32(&body).to_be_bytes());
            out
        }
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);

        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend(chunk(b"IHDR", &ihdr));
        out.extend(chunk(b"IDAT", &[0x78, 0x9c, 0x01, 0x00]));
        out.extend(chunk(b"IEND", b""));
        out
    }

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn base64_matches_the_standard_alphabet_and_padding() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        // Bytes above 0x7F must not be mangled.
        assert_eq!(base64_encode(&[0xFF, 0xFE, 0xFD]), "//79");
    }

    #[test]
    fn png_is_detected_by_magic_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "red.png", &png_bytes());
        let a = Attachment::load(&path).unwrap();
        assert!(a.is_image());
        assert_eq!(
            a.kind,
            AttachmentKind::Image {
                mime_type: "image/png".into()
            }
        );
        assert!(a.as_image().unwrap().data.starts_with("iVBOR"));
        // Images carry no message text; they travel in `images`.
        assert!(a.as_message_text().is_none());
    }

    /// Content wins over the extension: a mislabelled file must still be
    /// classified by what it actually is.
    #[test]
    fn extension_does_not_override_content() {
        let dir = tempfile::tempdir().unwrap();

        let png_as_txt = write(dir.path(), "actually.txt", &png_bytes());
        assert!(Attachment::load(&png_as_txt).unwrap().is_image());

        let text_as_png = write(dir.path(), "notreally.png", b"just text");
        let a = Attachment::load(&text_as_png).unwrap();
        assert!(!a.is_image());
        assert_eq!(a.kind, AttachmentKind::Text);
    }

    #[test]
    fn detects_the_common_image_formats() {
        let dir = tempfile::tempdir().unwrap();
        let cases: &[(&str, &[u8], &str)] = &[
            ("a.jpg", &[0xFF, 0xD8, 0xFF, 0xE0], "image/jpeg"),
            ("a.gif", b"GIF89a....", "image/gif"),
            ("a.bmp", b"BMxxxxxx", "image/bmp"),
            ("a.webp", b"RIFF\0\0\0\0WEBPVP8 ", "image/webp"),
        ];
        for (name, bytes, mime) in cases {
            let path = write(dir.path(), name, bytes);
            match Attachment::load(&path).unwrap().kind {
                AttachmentKind::Image { mime_type } => assert_eq!(&mime_type, mime, "{name}"),
                other => panic!("{name}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn text_files_are_inlined_with_a_language_hint() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "main.rs", b"fn main() {}\n");
        let a = Attachment::load(&path).unwrap();
        assert_eq!(a.kind, AttachmentKind::Text);

        let body = a.as_message_text().unwrap();
        assert!(body.contains("```rs"), "{body}");
        assert!(body.contains("fn main() {}"), "{body}");
        assert!(body.contains("main.rs"), "{body}");
    }

    /// Content containing a fence must not break out of the block.
    #[test]
    fn fences_grow_to_contain_backticks() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "doc.md", b"text\n```\ninner\n```\nmore");
        let body = Attachment::load(&path).unwrap().as_message_text().unwrap();
        assert!(
            body.contains("````"),
            "fence must be longer than the content's: {body}"
        );
        // The closing fence is the last line, so the block really is closed.
        assert!(body.trim_end().ends_with("````"), "{body}");
    }

    #[test]
    fn binary_files_are_referenced_not_inlined() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "blob.bin", &[0x00, 0xFF, 0xFE, 0x01]);
        let a = Attachment::load(&path).unwrap();
        assert_eq!(
            a.kind,
            AttachmentKind::Reference {
                reason: ReferenceReason::Binary
            }
        );
        let body = a.as_message_text().unwrap();
        assert!(body.contains("binary"), "{body}");
        assert!(body.contains("blob.bin"), "{body}");
    }

    #[test]
    fn large_text_files_are_referenced_so_the_agent_can_read_what_it_needs() {
        let dir = tempfile::tempdir().unwrap();
        let big = "x".repeat(MAX_INLINE_BYTES as usize + 1);
        let path = write(dir.path(), "big.log", big.as_bytes());
        let a = Attachment::load(&path).unwrap();
        assert_eq!(
            a.kind,
            AttachmentKind::Reference {
                reason: ReferenceReason::TooLarge
            }
        );
        let body = a.as_message_text().unwrap();
        assert!(body.contains("too large"), "{body}");
        assert!(!body.contains(&big), "contents must not be inlined");
    }

    #[test]
    fn oversized_images_are_rejected_with_a_reason() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = png_bytes();
        bytes.resize(MAX_IMAGE_BYTES as usize + 1, 0);
        let path = write(dir.path(), "huge.png", &bytes);
        assert!(matches!(
            Attachment::load(&path),
            Err(AttachError::ImageTooLarge { .. })
        ));
    }

    #[test]
    fn directories_and_missing_files_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            Attachment::load(dir.path()),
            Err(AttachError::IsDirectory { .. })
        ));
        assert!(matches!(
            Attachment::load(&dir.path().join("nope")),
            Err(AttachError::Io { .. })
        ));
    }

    #[test]
    fn clipboard_images_need_no_file() {
        let a = Attachment::from_image_bytes("pasted.png", "image/png", &png_bytes()).unwrap();
        assert!(a.is_image());
        assert_eq!(a.display_name(), "pasted.png");
        assert!(a.as_image().is_some());
    }

    fn image_attachment() -> Attachment {
        Attachment::from_image_bytes("shot.png", "image/png", &png_bytes()).unwrap()
    }

    fn text_attachment(dir: &Path) -> Attachment {
        Attachment::load(&write(dir, "notes.txt", b"hello")).unwrap()
    }

    #[test]
    fn compose_sends_images_separately_from_text() {
        let dir = tempfile::tempdir().unwrap();
        let (prompt, dropped) = compose(
            "look at this",
            &[image_attachment(), text_attachment(dir.path())],
            true,
        );
        assert!(dropped.is_empty());
        assert_eq!(prompt.images.len(), 1);
        assert!(prompt.message.starts_with("look at this"));
        assert!(prompt.message.contains("notes.txt"), "{}", prompt.message);
        // The image is not duplicated into the text.
        assert!(!prompt.message.contains("shot.png"));
    }

    /// A text-only model silently accepts and ignores images, so sending them
    /// anyway would drop the attachment with no feedback anywhere.
    #[test]
    fn images_are_withheld_from_models_that_cannot_read_them() {
        let (prompt, dropped) = compose("hi", &[image_attachment()], false);
        assert!(
            prompt.images.is_empty(),
            "must not send to a text-only model"
        );
        assert_eq!(dropped, vec!["shot.png"]);
        assert!(
            prompt.message.contains("cannot read images"),
            "{}",
            prompt.message
        );
        assert!(prompt.message.contains("shot.png"));
    }

    #[test]
    fn compose_without_attachments_is_just_the_text() {
        let (prompt, dropped) = compose("  plain  ", &[], true);
        assert_eq!(prompt.message, "plain");
        assert!(prompt.images.is_empty());
        assert!(dropped.is_empty());
    }

    #[test]
    fn an_attachment_alone_is_a_valid_prompt() {
        // Sending a file with no typed text must still produce a message.
        let (prompt, _) = compose("", &[image_attachment()], true);
        assert!(prompt.message.is_empty());
        assert_eq!(prompt.images.len(), 1);
    }

    #[test]
    fn multiple_images_are_all_carried() {
        let (prompt, _) = compose("two", &[image_attachment(), image_attachment()], true);
        assert_eq!(prompt.images.len(), 2);
    }

    #[test]
    fn empty_file_falls_back_to_its_extension() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(dir.path(), "empty.png", b"");
        // No magic bytes to read, so the extension is the only signal.
        assert!(Attachment::load(&path).unwrap().is_image());

        let unknown = write(dir.path(), "empty.txt", b"");
        assert_eq!(
            Attachment::load(&unknown).unwrap().kind,
            AttachmentKind::Text
        );
    }

    #[test]
    fn a_pasted_block_is_inlined_but_not_called_a_file() {
        // An agent told a file exists will try to read it, and there is no
        // such path: this text never touched the filesystem.
        let a = Attachment::from_pasted_text(1, "line one\nline two");
        let text = a.as_message_text().expect("pasted text is inlined");
        assert!(text.starts_with("Pasted text (pasted-1)"), "{text}");
        assert!(!text.contains("Attached file"), "{text}");
        assert!(text.contains("line one\nline two"), "{text}");
        // It travels as text, never in the images array.
        assert!(a.as_image().is_none());
        assert!(!a.is_image());
    }

    #[test]
    fn a_fence_inside_a_paste_does_not_end_the_block() {
        // Pasting markdown that already contains a fence is the common case
        // — it is usually output from something else.
        let a = Attachment::from_pasted_text(1, "```\ncode\n```");
        let text = a.as_message_text().unwrap();
        assert!(
            text.contains("````"),
            "fence must outlast the content: {text}"
        );
    }

    #[test]
    fn the_chip_counts_characters_not_bytes() {
        // Czech and emoji must not inflate the count the user reads.
        let a = Attachment::from_pasted_text(1, "příliš žluťoučký\nkůň");
        assert_eq!(a.text_length(), 20);
        assert_eq!(a.text_lines(), 2);
        assert_eq!(pasted_label(20, 2), "Pasted text · 20 chars, 2 lines");
        assert_eq!(pasted_label(20, 1), "Pasted text · 20 chars");
    }

    #[test]
    fn the_preview_cuts_on_characters_and_says_it_was_cut() {
        let a = Attachment::from_pasted_text(1, &"ř".repeat(50));
        let preview = a.preview(10);
        assert_eq!(
            preview.chars().count(),
            11,
            "ten characters plus the ellipsis"
        );
        assert!(preview.ends_with('\u{2026}'));
        // Nothing to cut: no ellipsis claiming there is more.
        assert_eq!(
            Attachment::from_pasted_text(1, "short").preview(10),
            "short"
        );
    }

    #[test]
    fn a_staged_paste_reaches_the_message_body() {
        // The whole point: staging it in the composer must not change what
        // the model receives compared with having typed it inline.
        let paste = Attachment::from_pasted_text(1, "ERROR: boom\n  at main");
        let (composed, dropped) = compose("why does this happen?", &[paste], true);
        assert!(dropped.is_empty());
        assert!(composed.images.is_empty());
        assert!(
            composed.message.starts_with("why does this happen?"),
            "{}",
            composed.message
        );
        assert!(
            composed.message.contains("ERROR: boom"),
            "{}",
            composed.message
        );
    }

    #[test]
    fn base64_round_trips_including_both_padding_lengths() {
        // The thumbnail is drawn from the decoded payload, so a decoder that
        // disagrees with the encoder shows a broken image for an attachment
        // the model receives perfectly well.
        for case in [
            b"".to_vec(),
            b"f".to_vec(),
            b"fo".to_vec(),
            b"foo".to_vec(),
            b"foob".to_vec(),
            (0u8..=255).collect::<Vec<u8>>(),
        ] {
            let encoded = base64_encode(&case);
            assert_eq!(base64_decode(&encoded).as_deref(), Some(case.as_slice()));
        }
    }

    #[test]
    fn corrupt_base64_decodes_to_nothing_rather_than_garbage() {
        assert_eq!(base64_decode("not base64!"), None);
        assert_eq!(base64_decode("Zg="), None, "length must be a multiple of 4");
        assert_eq!(
            base64_decode("Z==="),
            None,
            "three pad characters is not valid"
        );
    }

    #[test]
    fn only_an_image_yields_bytes_for_a_thumbnail() {
        let png = b"\x89PNG\r\n\x1a\n and then some";
        let image = Attachment::from_image_bytes("a.png", "image/png", png).unwrap();
        assert_eq!(image.image_bytes().as_deref(), Some(png.as_slice()));

        // Text has no payload to draw, and asking for one must not produce
        // an empty image that renders as a broken icon.
        assert!(Attachment::from_pasted_text(1, "hello")
            .image_bytes()
            .is_none());
    }
}
