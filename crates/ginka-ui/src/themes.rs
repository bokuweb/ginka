//! The reader's own themes: `themes/*.json` in Ginka's state directory.
//!
//! ```json
//! {
//!   "name": "Harbour",
//!   "appearance": "dark",
//!   "colors": { "bg.window": "#101820", "accent": "#7FD1C7" },
//!   "syntax": { "keyword": "#C39BD3" }
//! }
//! ```
//!
//! `colors` has the tokens of `assets/themes/*.json`. What a file leaves out is
//! the built-in theme's for its appearance, so two lines make a theme. A name
//! this build does not know refuses the file, as in `keymap.json`. Corners and
//! motion are not a theme's to change.
//!
//! A color theme written for VS Code can be brought in ([`import`]). It is
//! turned into a file like the above once, which is then the reader's to edit.

use crate::Mode;
use crate::palette::{Command, Entry};
use crate::theme::{Theme, ThemeAppearance, Tokens, contrast, parse_hex};
use gpui::{Hsla, Rgba};
use gpui_component::highlighter::HighlightTheme;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The largest theme file read. A theme is a few kilobytes.
const LARGEST: u64 = 2 * 1024 * 1024;
/// The contrast text is brought to when a theme is imported.
const READABLE: f32 = 4.5;
/// The same for code, where a theme means its comments to be quiet.
const READABLE_CODE: f32 = 3.;

/// What `syntax` may colour, each with the scopes an imported theme is asked
/// for, the first it has winning.
const SYNTAX: &[(&str, &[&str])] = &[
    ("attribute", &["entity.other.attribute-name"]),
    (
        "boolean",
        &["constant.language.boolean", "constant.language"],
    ),
    ("comment", &["comment.line"]),
    ("comment_doc", &["comment.block.documentation"]),
    ("constant", &["variable.other.constant", "constant.other"]),
    ("constructor", &["entity.name.function"]),
    ("enum", &["entity.name.type"]),
    ("function", &["entity.name.function", "support.function"]),
    ("keyword", &["keyword.control", "storage.type"]),
    ("label", &["entity.name.label"]),
    ("link_text", &["string.other.link"]),
    ("link_uri", &["markup.underline.link"]),
    ("number", &["constant.numeric"]),
    ("operator", &["keyword.operator"]),
    (
        "preproc",
        &["meta.preprocessor", "keyword.control.directive"],
    ),
    (
        "property",
        &["variable.other.property", "support.type.property-name"],
    ),
    ("punctuation", &["punctuation"]),
    ("punctuation.bracket", &["punctuation"]),
    ("punctuation.delimiter", &["punctuation.separator"]),
    ("string", &["string.quoted"]),
    ("string.escape", &["constant.character.escape"]),
    ("string.regex", &["string.regexp"]),
    ("tag", &["entity.name.tag"]),
    ("title", &["markup.heading", "entity.name.section"]),
    ("type", &["entity.name.type", "support.type"]),
    ("variable", &["variable.other.readwrite", "variable.other"]),
    ("variable.special", &["variable.language"]),
    ("variant", &["variable.other.enummember", "constant.other"]),
];

/// A theme as it is written in its file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    appearance: ThemeAppearance,
    #[serde(default)]
    colors: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    syntax: BTreeMap<String, String>,
}

/// A theme file there is to choose, or one that cannot be used and why.
#[derive(Debug, Clone)]
pub struct Listed {
    /// The file's name without `.json`, which is what the settings keep.
    pub id: String,
    /// The theme, or what is wrong with the file.
    pub theme: Result<Tokens, String>,
}

/// Where theme `id` is in `dir`. Nothing that is not a plain file name.
pub fn path(dir: &Path, id: &str) -> Option<PathBuf> {
    let plain = !id.is_empty() && !id.starts_with('.') && !id.contains(['/', '\\', ':']);
    plain.then(|| dir.join(format!("{id}.json")))
}

/// Every theme file in `dir`, by name.
pub fn list(dir: &Path) -> Vec<Listed> {
    let mut found: Vec<Listed> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_suffix(".json")?.to_string();
            path(dir, &id)?;
            let theme = load(dir, &id).map(|theme| theme.tokens);
            Some(Listed { id, theme })
        })
        .collect();
    found.sort_by_key(|listed| match &listed.theme {
        Ok(tokens) => (tokens.name.to_lowercase(), listed.id.clone()),
        Err(_) => (listed.id.to_lowercase(), listed.id.clone()),
    });
    found
}

/// The palette's lines for choosing one of `listed`, or the built-in themes
/// again. None when there are no others to choose.
pub fn entries(listed: &[Listed]) -> Vec<Entry> {
    let own = listed.iter().filter_map(|listed| {
        let theme = listed.theme.as_ref().ok()?;
        Some((
            Some(listed.id.clone()),
            theme.name.clone(),
            theme.appearance,
        ))
    });
    let mut all: Vec<_> = own.collect();
    if all.is_empty() {
        return Vec::new();
    }
    all.extend([Mode::Dark, Mode::Light].map(|mode| {
        let built_in = Tokens::load(mode);
        (None, built_in.name, built_in.appearance)
    }));
    all.into_iter()
        .map(|(id, name, appearance)| Entry {
            // No file's name has a slash.
            id: format!("theme:{}", id.clone().unwrap_or_else(|| format!("/{name}"))),
            label: rust_i18n::t!("palette.theme", name = name).to_string(),
            hint: None,
            command: Command::Theme(id, appearance),
        })
        .collect()
}

/// Theme `id` of `dir`.
pub fn load(dir: &Path, id: &str) -> Result<Theme, String> {
    let path = path(dir, id).ok_or_else(|| format!("`{id}` is not a theme's name"))?;
    parse(&read(&path)?)
}

/// The theme a window in `mode` is painted with: `id`'s of `dir`, or the
/// built-in one when none was chosen or the chosen one cannot be used, with the
/// reason.
pub fn resolve(dir: &Path, id: Option<&str>, mode: Mode) -> (Theme, Option<String>) {
    let Some(id) = id else {
        return (Theme::built_in(mode), None);
    };
    match load(dir, id) {
        Ok(theme) if theme.tokens.appearance == mode.into() => (theme, None),
        Ok(_) => {
            let problem = rust_i18n::t!("themes.other_appearance", name = id).to_string();
            (Theme::built_in(mode), Some(problem))
        }
        Err(error) => (Theme::built_in(mode), Some(format!("{id}.json: {error}"))),
    }
}

fn read(path: &Path) -> Result<String, String> {
    let size = std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .len();
    if size > LARGEST {
        return Err(rust_i18n::t!("themes.too_large").to_string());
    }
    std::fs::read_to_string(path).map_err(|error| error.to_string())
}

/// Read a theme file's text.
pub fn parse(text: &str) -> Result<Theme, String> {
    let file: File = serde_json::from_str(text).map_err(|error| error.to_string())?;
    file.theme()
}

impl File {
    fn theme(&self) -> Result<Theme, String> {
        let mode = match self.appearance {
            ThemeAppearance::Dark => Mode::Dark,
            ThemeAppearance::Light => Mode::Light,
        };
        let Theme { tokens, syntax } = Theme::built_in(mode);
        let tokens = tokens.with(self.name.clone(), &self.colors)?;

        // Code is painted on the theme's own ground whether or not it has
        // colours for it.
        let colors = tokens.colors();
        let mut style = serde_json::to_value(&syntax.style).map_err(|error| error.to_string())?;
        style["editor.background"] = hex(colors.bg_window_opaque()).into();
        style["editor.foreground"] = hex(colors.text_primary).into();
        style["editor.active_line.background"] = hex(colors.row_hover()).into();
        style["editor.line_number"] = hex(colors.text_muted).into();
        style["editor.active_line_number"] = hex(colors.text_primary).into();
        for (name, color) in &self.syntax {
            if !SYNTAX.iter().any(|(known, _)| known == name) {
                return Err(format!("`{name}` is not a kind of code a theme can colour"));
            }
            parse_hex(color).map_err(|error| format!("{name}: {error}"))?;
            match &mut style["syntax"][name] {
                Value::Object(style) => {
                    style.insert("color".into(), color.clone().into());
                }
                none => *none = serde_json::json!({ "color": color }),
            }
        }
        let style = serde_json::from_value(style).map_err(|error| error.to_string())?;
        let syntax = Arc::new(HighlightTheme {
            name: self.name.clone(),
            appearance: syntax.appearance,
            style,
        });
        Ok(Theme { tokens, syntax })
    }
}

/// Put the theme in the file at `from` into `dir`, and answer with its id. It
/// is one of Ginka's or a VS Code color theme; anything else is refused and
/// nothing is written.
pub fn import(dir: &Path, from: &Path) -> Result<(String, ThemeAppearance), String> {
    let text = read(from)?;
    let stem = from.file_stem().unwrap_or_default().to_string_lossy();
    let file = converted(&text, &stem)?;
    file.theme()?;
    Ok((write(dir, &file)?, file.appearance))
}

/// Write the theme on screen to a file of its own in `dir`, for the reader to
/// edit, and answer with its id.
pub fn copy(dir: &Path, theme: &Tokens, name: String) -> Result<String, String> {
    write(
        dir,
        &File {
            name,
            appearance: theme.appearance,
            colors: theme
                .colors()
                .named()
                .map(|(name, color)| (name.into(), hex(color)))
                .into(),
            syntax: BTreeMap::new(),
        },
    )
}

/// Write `file` under a name nothing in `dir` has.
fn write(dir: &Path, file: &File) -> Result<String, String> {
    use std::io::Write as _;
    std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let text = serde_json::to_string_pretty(file).map_err(|error| error.to_string())? + "\n";
    let base = slug(&file.name);
    for count in 1..1000 {
        let id = match count {
            1 => base.clone(),
            _ => format!("{base}-{count}"),
        };
        let path = dir.join(format!("{id}.json"));
        let opened = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path);
        match opened {
            Ok(mut made) => {
                made.write_all(text.as_bytes())
                    .map_err(|error| error.to_string())?;
                return Ok(id);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Err(format!("there are too many themes named {}", file.name))
}

fn slug(name: &str) -> String {
    let mut slug = String::new();
    for letter in name.to_lowercase().chars().take(60) {
        if letter.is_alphanumeric() {
            slug.push(letter);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    match slug.trim_end_matches('-') {
        "" => "theme".into(),
        slug => slug.into(),
    }
}

/// `text` as one of Ginka's theme files.
fn converted(text: &str, stem: &str) -> Result<File, String> {
    let value: Value =
        serde_json::from_str(&plain_json(text)).map_err(|error| error.to_string())?;
    if value.get("appearance").is_some() {
        return serde_json::from_value(value).map_err(|error| error.to_string());
    }
    from_vscode(&value, stem).ok_or_else(|| rust_i18n::t!("themes.not_a_theme").to_string())
}

/// A VS Code color theme with Ginka's tokens.
///
/// Its ground, text and named colours are kept. What lies on the ground is
/// worked out from it rather than read, because Ginka stacks its surfaces in
/// an order VS Code's do not promise, and text is moved away from them until
/// it can be read.
fn from_vscode(value: &Value, stem: &str) -> Option<File> {
    let workbench = value.get("colors").and_then(Value::as_object);
    let own = |names: &[&str]| {
        let workbench = workbench?;
        names
            .iter()
            .find_map(|name| vscode_color(workbench.get(*name)?.as_str()?))
    };
    let rules = Rules::read(value.get("tokenColors"));
    let kind = value.get("type").and_then(Value::as_str);
    let ground = own(&["editor.background", "sideBar.background"]);
    if ground.is_none() && kind.is_none() {
        return None;
    }
    let light = match kind {
        Some(kind) => kind.to_lowercase().ends_with("light"),
        None => ground.is_some_and(|ground| ground.l > 0.5),
    };
    let (mode, appearance) = match light {
        true => (Mode::Light, ThemeAppearance::Light),
        false => (Mode::Dark, ThemeAppearance::Dark),
    };
    let built_in = Tokens::load(mode);
    let mut colors = *built_in.colors();

    let solid = |color: Hsla| Hsla { a: 1., ..color };
    let ground = solid(ground.unwrap_or(colors.bg_window));
    let over = |color: Hsla| ground.blend(color);
    let toward = |color: Hsla, other: Hsla, share: f32| color.blend(other.opacity(share));
    let (white, black) = (gpui::white(), gpui::black());
    // Mostly the theme's own: a blurred desktop under a coloured ground makes
    // a third colour neither of them has.
    colors.bg_window = Hsla { a: 0.9, ..ground };
    (colors.bg_surface, colors.bg_raised) = match light {
        true => (toward(ground, white, 0.7), toward(ground, black, 0.035)),
        false => (toward(ground, white, 0.045), toward(ground, white, 0.085)),
    };
    colors.bg_surface.a = 0.9;
    colors.bg_raised.a = 0.9;
    colors.bg_terminal = own(&["terminal.background"]).map_or(ground, over);

    let text = own(&["foreground", "editor.foreground"]).map_or(colors.text_primary, over);
    colors.text_primary = text;
    let grounds = colors.grounds();
    let text = readable(text, &grounds, READABLE, light);
    colors.text_primary = text;
    colors.text_secondary = readable(toward(text, ground, 0.22), &grounds, READABLE, light);
    colors.text_muted = readable(toward(text, ground, 0.4), &grounds, READABLE, light);

    let named = |names: &[&str], built_in: Hsla| {
        let color = own(names).map_or(built_in, over);
        // A status word lies on a wash of its own colour.
        let washed = |color: Hsla| -> Vec<Hsla> {
            let under = grounds.iter().map(|under| under.blend(colors.wash(color)));
            grounds.iter().copied().chain(under).collect()
        };
        let mut color = solid(color);
        for _ in 0..3 {
            color = readable(color, &washed(color), READABLE, light);
        }
        color
    };
    let accent = named(
        &["textLink.foreground", "button.background", "focusBorder"],
        colors.accent,
    );
    let working = named(
        &["terminal.ansiBlue", "editorInfo.foreground"],
        colors.status_working,
    );
    let attention = named(
        &["terminal.ansiYellow", "editorWarning.foreground"],
        colors.status_attention,
    );
    let done = named(
        &[
            "terminal.ansiGreen",
            "gitDecoration.addedResourceForeground",
        ],
        colors.status_done,
    );
    let error = named(
        &[
            "terminal.ansiRed",
            "errorForeground",
            "editorError.foreground",
        ],
        colors.status_error,
    );
    colors.accent = accent;
    colors.status_working = working;
    colors.status_attention = attention;
    colors.status_done = done;
    colors.status_error = error;

    let code = own(&["editor.foreground"]).map_or(text, over);
    let on = [ground, colors.bg_surface];
    let syntax = SYNTAX
        .iter()
        .filter(|_| !rules.0.is_empty())
        .map(|(name, scopes)| {
            let color = scopes.iter().find_map(|scope| rules.color(scope));
            let color = readable(solid(color.map_or(code, over)), &on, READABLE_CODE, light);
            (name.to_string(), hex(color))
        })
        .collect();
    let name = value.get("name").and_then(Value::as_str).map(str::trim);
    Some(File {
        name: name
            .filter(|name| !name.is_empty())
            .unwrap_or(stem)
            .to_string(),
        appearance,
        colors: colors
            .named()
            .map(|(name, color)| (name.into(), hex(color)))
            .into(),
        syntax,
    })
}

/// What a VS Code theme colours code with: a scope, and its colour.
struct Rules(Vec<(String, Hsla)>);

impl Rules {
    fn read(rules: Option<&Value>) -> Self {
        let mut read = Vec::new();
        for rule in rules.and_then(Value::as_array).into_iter().flatten() {
            let Some(color) = rule["settings"]["foreground"]
                .as_str()
                .and_then(vscode_color)
            else {
                continue;
            };
            let scopes: Vec<&str> = match &rule["scope"] {
                Value::String(scopes) => scopes.split(',').collect(),
                Value::Array(scopes) => scopes.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            for scope in scopes {
                let scope = scope.trim();
                // One scope inside another says something about a language,
                // not about code.
                if !scope.is_empty() && !scope.contains(' ') {
                    read.push((scope.to_string(), color));
                }
            }
        }
        Self(read)
    }

    /// The colour of `scope`: the closest rule's, the later of two as close.
    fn color(&self, scope: &str) -> Option<Hsla> {
        self.0
            .iter()
            .filter(|(rule, _)| {
                scope
                    .strip_prefix(rule.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
            })
            .max_by_key(|(rule, _)| rule.len())
            .map(|(_, color)| *color)
    }
}

/// `color` moved towards white, or on a light theme black, until it has
/// `enough` contrast with each of `grounds`.
fn readable(color: Hsla, grounds: &[Hsla], enough: f32, light: bool) -> Hsla {
    let end = if light { gpui::black() } else { gpui::white() };
    (0..=40)
        .map(|step| color.blend(end.opacity(step as f32 / 40.)))
        .find(|color| {
            grounds
                .iter()
                .all(|ground| contrast(*color, *ground) >= enough)
        })
        .unwrap_or(end)
}

/// A colour as VS Code writes it: `#RGB`, `#RGBA`, `#RRGGBB` or `#RRGGBBAA`.
fn vscode_color(text: &str) -> Option<Hsla> {
    let digits = text.trim().strip_prefix('#')?;
    if !digits.is_ascii() {
        return None;
    }
    let digits = match digits.len() {
        3 | 4 => digits.chars().flat_map(|digit| [digit, digit]).collect(),
        _ => digits.to_string(),
    };
    parse_hex(&digits).ok()
}

fn hex(color: Hsla) -> String {
    let Rgba { r, g, b, a } = color.into();
    let [r, g, b, a] = [r, g, b, a].map(|channel| (channel.clamp(0., 1.) * 255.).round() as u8);
    match a {
        255 => format!("#{r:02X}{g:02X}{b:02X}"),
        _ => format!("#{r:02X}{g:02X}{b:02X}{a:02X}"),
    }
}

/// `text` without the comments and trailing commas VS Code allows.
fn plain_json(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}');
    let mut plain = String::with_capacity(text.len());
    let mut letters = text.chars().peekable();
    // Where a comma stands that nothing has followed yet.
    let mut comma = None;
    while let Some(letter) = letters.next() {
        match (letter, letters.peek()) {
            ('"', _) => {
                comma = None;
                plain.push('"');
                while let Some(letter) = letters.next() {
                    plain.push(letter);
                    match letter {
                        '\\' => plain.extend(letters.next()),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            ('/', Some('/')) => while letters.next_if(|letter| *letter != '\n').is_some() {},
            ('/', Some('*')) => {
                letters.next();
                let mut last = ' ';
                for letter in letters.by_ref() {
                    if last == '*' && letter == '/' {
                        break;
                    }
                    last = letter;
                }
            }
            (letter, _) => {
                if matches!(letter, '}' | ']')
                    && let Some(at) = comma
                {
                    plain.replace_range(at..at + 1, " ");
                }
                if letter == ',' {
                    comma = Some(plain.len());
                } else if !letter.is_whitespace() {
                    comma = None;
                }
                plain.push(letter);
            }
        }
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    const VSCODE: &str = r##"{
        // A theme as an extension ships it.
        "name": "Night // Harbour",
        "type": "dark",
        "colors": {
            "editor.background": "#102030",
            "editor.foreground": "#cde",
            "textLink.foreground": "#203a60", /* too dark to read */
            "terminal.ansiGreen": "#88ffaa80",
        },
        "tokenColors": [
            { "settings": { "foreground": "#ffffff" } },
            { "scope": "keyword, storage", "settings": { "foreground": "#ff79c6" } },
            { "scope": ["keyword.operator", "source.js string"], "settings": { "foreground": "#ffb86c" } },
            { "scope": "comment", "settings": { "fontStyle": "italic", "foreground": "#6272a4" } },
        ],
    }"##;

    fn files(dir: &Path) -> Vec<String> {
        list(dir).into_iter().map(|listed| listed.id).collect()
    }

    #[test]
    fn a_theme_says_only_what_it_changes() {
        let theme = parse(
            r##"{ "name": "Mine", "appearance": "light",
                 "colors": { "accent": "#FF0000" }, "syntax": { "keyword": "#00FF00" } }"##,
        )
        .unwrap();
        let (own, built_in) = (theme.tokens.colors(), Tokens::load(Mode::Light));
        assert_eq!(hex(own.accent), "#FF0000");
        assert_eq!(own.text_primary, built_in.colors().text_primary);
        assert!(own.light(), "what is worked out from the colours follows");
        assert_eq!(theme.tokens.radius.control, built_in.radius.control);
        let keyword = theme.syntax.style.syntax.style("keyword").unwrap();
        assert_eq!(keyword.color.map(hex).as_deref(), Some("#00FF00"));
        let string = |theme: &Theme| theme.syntax.style.syntax.style("string").unwrap().color;
        assert_eq!(string(&theme), string(&Theme::built_in(Mode::Light)));
    }

    #[test]
    fn a_theme_with_a_mistake_is_refused_whole() {
        for (wrong, said) in [
            (r##""colors": { "bg.widnow": "#000000" }"##, "bg.widnow"),
            (r##""colors": { "accent": "red" }"##, "accent"),
            (r##""syntax": { "keywords": "#000000" }"##, "keywords"),
            (r##""syntax": { "keyword": "#00" }"##, "keyword"),
            (r##""radius": { "control": 20 }"##, "radius"),
        ] {
            let text = format!(r#"{{ "name": "x", "appearance": "dark", {wrong} }}"#);
            let error = parse(&text).err().unwrap();
            assert!(error.contains(said), "{said}: {error}");
        }
    }

    #[test]
    fn a_vscode_theme_keeps_its_colours_and_can_be_read() {
        let file = converted(VSCODE, "file-name").unwrap();
        assert_eq!(file.name, "Night // Harbour");
        let theme = file.theme().unwrap();
        let colors = *theme.tokens.colors();
        assert_eq!(hex(colors.reading()), "#102030");
        assert_eq!(file.syntax["keyword"], "#FF79C6");
        assert_eq!(file.syntax["operator"], "#FFB86C", "the closer rule");
        assert_eq!(file.syntax["string"], "#CCDDEE", "no rule: the code's own");
        for ground in colors.grounds() {
            for text in [
                colors.text_primary,
                colors.text_secondary,
                colors.text_muted,
                colors.accent,
                colors.status_done,
                colors.status_error,
            ] {
                let ratio = contrast(text, ground);
                assert!(ratio >= 4.4, "{} on {}: {ratio}", hex(text), hex(ground));
            }
        }
    }

    #[test]
    fn a_light_vscode_theme_is_known_by_its_ground() {
        let file = converted(
            r##"{ "colors": { "editor.background": "#fdf6e3" } }"##,
            "Sand",
        )
        .unwrap();
        assert_eq!(
            (file.name.as_str(), file.appearance),
            ("Sand", ThemeAppearance::Light)
        );
        assert!(file.syntax.is_empty(), "it has none of its own");
        let colors = *file.theme().unwrap().tokens.colors();
        for ground in colors.grounds() {
            assert!(contrast(colors.text_muted, ground) >= 4.4);
        }
    }

    #[test]
    fn what_is_not_a_theme_is_not_imported() {
        let home = tempfile::tempdir().unwrap();
        let from = home.path().join("package.json");
        for text in [r#"{ "name": "x" }"#, "[]", "no json", "{"] {
            std::fs::write(&from, text).unwrap();
            assert!(
                import(&home.path().join("themes"), &from).is_err(),
                "{text}"
            );
        }
        assert!(!home.path().join("themes").exists());
    }

    #[test]
    fn imports_and_copies_never_replace_a_file() {
        let home = tempfile::tempdir().unwrap();
        let (dir, from) = (home.path().join("themes"), home.path().join("t.json"));
        std::fs::write(&from, VSCODE).unwrap();
        let (first, appearance) = import(&dir, &from).unwrap();
        assert_eq!(first, "night-harbour");
        assert_eq!(appearance, ThemeAppearance::Dark);
        assert_eq!(import(&dir, &from).unwrap().0, "night-harbour-2");
        // What Ginka wrote is a theme of its own, and imports as it is.
        let own = path(&dir, &first).unwrap();
        assert_eq!(import(&dir, &own).unwrap().0, "night-harbour-3");

        let built_in = Tokens::load(Mode::Light);
        let id = copy(&dir, &built_in, "私の / テーマ".into()).unwrap();
        let copied = load(&dir, &id).unwrap();
        for ((name, was), (_, is)) in built_in
            .colors()
            .named()
            .iter()
            .zip(copied.tokens.colors().named())
        {
            assert_eq!(hex(*was), hex(is), "{name}");
        }
        assert_eq!(files(&dir).len(), 4);
    }

    #[test]
    fn a_theme_that_cannot_be_used_gives_way_to_the_built_in_one() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path();
        std::fs::write(dir.join("broken.json"), "{").unwrap();
        std::fs::write(
            dir.join("day.json"),
            r#"{ "name": "Day", "appearance": "light" }"#,
        )
        .unwrap();
        let name = |id, mode| {
            let (theme, problem) = resolve(dir, id, mode);
            (theme.tokens.name, problem.is_some())
        };
        let dark = Tokens::load(Mode::Dark).name;
        assert_eq!(name(None, Mode::Dark), (dark.clone(), false));
        assert_eq!(name(Some("day"), Mode::Light), ("Day".into(), false));
        for id in ["broken", "day", "gone", "../day", ""] {
            assert_eq!(name(Some(id), Mode::Dark), (dark.clone(), true), "{id}");
        }
        let listed = list(dir);
        assert_eq!(files(dir), ["broken", "day"]);
        assert!(listed[0].theme.is_err() && listed[1].theme.is_ok());
        let day = Command::Theme(Some("day".into()), ThemeAppearance::Light);
        let offered = entries(&listed);
        assert_eq!(offered.len(), 3, "the usable one and the built-in two");
        assert_eq!(offered[0].command, day);
        assert!(entries(&listed[..1]).is_empty());
    }

    #[test]
    fn comments_and_trailing_commas_go_and_strings_stay() {
        let text = "\u{feff}{ \"a\": \"// , ]\\\"\", /* x, } */ \"b\": [1, 2, ], // y\n }";
        let value: Value = serde_json::from_str(&plain_json(text)).unwrap();
        assert_eq!(value, serde_json::json!({ "a": "// , ]\"", "b": [1, 2] }));
    }
}
