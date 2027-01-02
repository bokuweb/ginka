//! The pictures of a conversation.
//!
//! The engine keeps a conversation as text, and sends all of it with every
//! request. So a picture is a file in the conversation's own directory, and
//! the conversation holds its name: on a line of its own under a prompt, or
//! in what a tool gave. [`show`] puts the pictures in their places just
//! before a request is sent.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The largest picture taken.
pub const LARGEST: usize = 12 * 1024 * 1024;
/// The largest drawing: one holds the picture it was made over, as text.
const LARGEST_DRAWING: usize = 32 * 1024 * 1024;
/// The longest side a drawing is made into a picture at. The model's server
/// makes anything larger smaller.
const LONGEST_SIDE: f32 = 2048.0;
/// The most pictures in one request, and the most bytes of them. The newest
/// are what the work is about.
const MOST: usize = 20;
const MOST_BYTES: u64 = 30 * 1024 * 1024;
/// How many of the oldest are left out at a time: each time is a prompt the
/// server has not cached.
const AT_A_TIME: usize = 5;

/// Where a request item says which picture goes there.
const PLACE: &str = "ginka-image:";

/// The pictures of one conversation.
#[derive(Debug, Clone)]
pub struct Images {
    directory: PathBuf,
}

impl Images {
    /// Those kept in `directory`, which is made with the first.
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    /// Keep a picture and say what it is called here, or why it cannot be
    /// one. A drawing is kept as the picture it makes.
    pub fn keep(&self, bytes: &[u8]) -> Result<String, String> {
        let drawn;
        let (bytes, extension) = match extension(bytes) {
            Some(extension) => (bytes, extension),
            None if is_drawing(bytes) && bytes.len() <= LARGEST_DRAWING => {
                drawn = draw(bytes)?;
                (drawn.as_slice(), "png")
            }
            None => return Err("it is not a PNG, JPEG, GIF, WebP or SVG picture".to_string()),
        };
        if bytes.len() > LARGEST {
            return Err(format!(
                "it is {} bytes, and the largest picture that can be shown is {LARGEST}",
                bytes.len()
            ));
        }
        let name = format!("{}.{extension}", uuid::Uuid::new_v4().simple());
        std::fs::create_dir_all(&self.directory)
            .and_then(|()| std::fs::write(self.directory.join(&name), bytes))
            .map_err(|error| format!("it could not be kept: {error}"))?;
        Ok(name)
    }

    /// The file of a picture kept here. A name can come from anywhere a
    /// conversation does, so only one this could have made is looked for.
    fn file(&self, name: &str) -> Option<(PathBuf, &'static str)> {
        kind(name).map(|kind| (self.directory.join(name), kind))
    }

    fn size(&self, name: &str) -> Option<u64> {
        Some(std::fs::metadata(self.file(name)?.0).ok()?.len())
    }

    fn url(&self, name: &str) -> Option<String> {
        let (file, kind) = self.file(name)?;
        let bytes = std::fs::read(file).ok()?;
        Some(format!("data:{kind};base64,{}", BASE64.encode(bytes)))
    }
}

/// The media type a picture kept here goes by, or `None` for a name this
/// never makes.
fn kind(name: &str) -> Option<&'static str> {
    let (id, extension) = name.split_once('.')?;
    let kind = match extension {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    };
    (id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit())).then_some(kind)
}

/// What kind of picture these bytes are, as the end of a file's name.
fn extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        Some("jpg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}

fn is_drawing(bytes: &[u8]) -> bool {
    let start = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
    start.trim_start().starts_with('<') && start.contains("<svg")
}

/// Whether a file's first bytes are those of something [`Images::keep`] takes.
pub fn is_picture(file: &Path) -> bool {
    use std::io::Read as _;
    let mut start = Vec::new();
    let read = std::fs::File::open(file).and_then(|file| file.take(1024).read_to_end(&mut start));
    read.is_ok() && (extension(&start).is_some() || is_drawing(&start))
}

/// An SVG as a PNG. Nothing outside the drawing is read for it, whatever it
/// points to.
fn draw(bytes: &[u8]) -> Result<Vec<u8>, String> {
    use resvg::{tiny_skia, usvg};
    let cannot = |error: &dyn std::fmt::Display| format!("the SVG cannot be drawn: {error}");
    let mut options = usvg::Options::default();
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    if has_words(bytes) {
        let fonts = options.fontdb_mut();
        fonts.load_system_fonts();
        // What a drawing asks for when it only wants letters is not on every
        // machine, and words without a font are left out of the picture.
        let family = ["Helvetica", "Arial", "Noto Sans", "DejaVu Sans"]
            .into_iter()
            .map(str::to_string)
            .find(|family| {
                fonts
                    .faces()
                    .any(|face| face.families.iter().any(|(name, _)| name == family))
            })
            .or_else(|| Some(fonts.faces().next()?.families.first()?.0.clone()));
        if let Some(family) = family {
            fonts.set_sans_serif_family(&family);
            options.font_family = family;
        }
    }
    let tree = usvg::Tree::from_data(bytes, &options).map_err(|error| cannot(&error))?;
    let (width, height) = (tree.size().width(), tree.size().height());
    let scale = (LONGEST_SIDE / width.max(height)).min(1.0);
    let side = |length: f32| (length * scale).ceil().max(1.0) as u32;
    let mut canvas = tiny_skia::Pixmap::new(side(width), side(height))
        .ok_or_else(|| cannot(&"it has no size"))?;
    // Black lines on nothing would be black on black.
    canvas.fill(tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut canvas.as_mut(),
    );
    canvas.encode_png().map_err(|error| cannot(&error))
}

/// Whether a drawing has words in it, and so needs the fonts looked up.
fn has_words(bytes: &[u8]) -> bool {
    bytes.windows(5).any(|window| window == b"<text")
}

/// The line that stands for a picture under a prompt.
pub fn mark(name: &str) -> String {
    format!("<picture {name}>")
}

/// A prompt's words, and the names of the pictures under them.
pub fn unmark(text: &str) -> (&str, Vec<&str>) {
    let mut words = text;
    let mut names = Vec::new();
    loop {
        let (before, last) = words.rsplit_once('\n').unwrap_or(("", words));
        let Some(name) = last
            .strip_prefix("<picture ")
            .and_then(|rest| rest.strip_suffix('>'))
            .filter(|name| kind(name).is_some())
        else {
            names.reverse();
            return (words.trim_end_matches('\n'), names);
        };
        names.push(name);
        words = before;
        if words.is_empty() {
            names.reverse();
            return (words, names);
        }
    }
}

/// The request part that is to become a picture.
pub fn place(name: &str) -> Value {
    json!({"type": "input_image", "image_url": format!("{PLACE}{name}")})
}

/// Put the pictures in the places for them, as many of the newest as fit, or
/// with `none`, say in each why there is none. Whether any was put in.
pub fn show(input: &mut [Value], images: &Images, none: Option<&str>) -> bool {
    let mut places: Vec<&mut Value> = input
        .iter_mut()
        .flat_map(|item| {
            // A message's parts, and a tool's.
            let key = if item["type"] == "function_call_output" {
                "output"
            } else {
                "content"
            };
            item.get_mut(key)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
        })
        .filter(|part| part["type"] == "input_image")
        .collect();
    let name = |part: &Value| {
        part["image_url"]
            .as_str()
            .and_then(|place| place.strip_prefix(PLACE))
            .unwrap_or_default()
            .to_string()
    };
    let sizes: Vec<u64> = places
        .iter()
        .map(|part| images.size(&name(part)).unwrap_or(0))
        .collect();
    let first = first_shown(&sizes);
    let mut any = false;
    for (index, part) in places.iter_mut().enumerate() {
        let instead = match none {
            Some(reason) => format!("(A picture that could not be shown: {reason})"),
            None if index < first => {
                "(An earlier picture, left out now. View it again if it is needed.)".to_string()
            }
            None => match images.url(&name(part)) {
                Some(url) => {
                    part["image_url"] = json!(url);
                    any = true;
                    continue;
                }
                None => "(A picture that is no longer there.)".to_string(),
            },
        };
        **part = json!({"type": "input_text", "text": instead});
    }
    any
}

/// The first picture that is sent, given the size of each.
fn first_shown(sizes: &[u64]) -> usize {
    let mut first = 0;
    while sizes.len() - first > MOST || sizes[first..].iter().sum::<u64>() > MOST_BYTES {
        first = (first + AT_A_TIME).min(sizes.len() - 1);
        if first == sizes.len() - 1 {
            break;
        }
    }
    first
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAWING: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="4000" height="1000"><rect width="4000" height="1000" fill="#f00"/><image href="/etc/hostname" width="10" height="10"/></svg>"##;

    #[test]
    fn a_drawing_becomes_a_picture_no_larger_than_is_looked_at() {
        let directory = tempfile::tempdir().unwrap();
        let images = Images::new(directory.path().join("images"));
        let name = images.keep(DRAWING.as_bytes()).unwrap();
        let png = std::fs::read(images.file(&name).unwrap().0).unwrap();
        assert!(name.ends_with(".png"));
        assert_eq!(png[16..24], [0, 0, 8, 0, 0, 0, 2, 0], "2048 by 512");
        assert!(
            images
                .url(&name)
                .unwrap()
                .starts_with("data:image/png;base64,")
        );

        // Words are in the picture, where there is a font at all.
        let mut fonts = resvg::usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        if !fonts.is_empty() {
            let drawing = |words: &str| {
                let drawing = format!(
                    r##"<svg xmlns="http://www.w3.org/2000/svg" width="99" height="30"><text x="5" y="20" font-family="sans-serif">{words}</text></svg>"##
                );
                let name = images.keep(drawing.as_bytes()).unwrap();
                images.url(&name).unwrap()
            };
            assert_ne!(drawing("Here"), drawing(""));
        }

        assert!(images.keep(b"hello").unwrap_err().contains("not a PNG"));
        assert!(images.keep(&vec![0; LARGEST + 1]).is_err());
        assert!(
            images
                .keep(b"<svg")
                .unwrap_err()
                .contains("cannot be drawn")
        );
    }

    #[test]
    fn a_name_never_leads_out_of_the_conversation() {
        let images = Images::new("/tmp/x".into());
        for name in ["../key.png", "/etc/passwd", "", "a.png", "../../openai-key"] {
            assert!(images.file(name).is_none(), "{name}");
        }
    }

    #[test]
    fn the_pictures_under_a_prompt_are_told_from_its_words() {
        let (one, two) = (
            format!("{}.png", "a".repeat(32)),
            format!("{}.jpg", "b".repeat(32)),
        );
        let text = format!("Look\nhere\n\n{}\n{}", mark(&one), mark(&two));
        assert_eq!(unmark(&text), ("Look\nhere", vec![&one[..], &two[..]]));
        assert_eq!(unmark(&mark(&one)), ("", vec![&one[..]]));
        assert_eq!(unmark("<picture a.png>"), ("<picture a.png>", vec![]));
        assert_eq!(unmark("<picture a> no"), ("<picture a> no", vec![]));
        assert_eq!(unmark(""), ("", vec![]));
    }

    #[test]
    fn the_oldest_pictures_are_left_out_a_few_at_a_time() {
        assert_eq!(first_shown(&[]), 0);
        assert_eq!(first_shown(&[1; 20]), 0);
        assert_eq!(first_shown(&[1; 21]), 5);
        assert_eq!(first_shown(&[1; 25]), 5);
        assert_eq!(first_shown(&[1; 26]), 10);
        let large = LARGEST as u64;
        assert_eq!(first_shown(&[large; 2]), 0);
        assert_eq!(first_shown(&[large; 4]), 3);
    }
}
