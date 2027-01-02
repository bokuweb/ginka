//! Mathematics in an answer.
//!
//! Agents write it as TeX: `$$…$$` or `\[…\]` on lines of its own, `$…$` or
//! `\(…\)` in a sentence. The markdown view knows neither. A formula of its
//! own is handed to it as a ```` ```math ```` block, which GitHub writes too,
//! and drawn typeset. One in a sentence becomes the characters Unicode has for
//! it, so that it wraps, is selected and is read like the words around it; one
//! that has no such form is shown as the source it is.

use gpui::ElementId;
use gpui::{
    App, Hsla, Image, ImageFormat, InteractiveElement as _, IntoElement, ParentElement as _,
};
use gpui::{StatefulInteractiveElement as _, Styled as _, div, img, px};
use gpui_component::ActiveTheme as _;
use gpui_component::text::{MarkdownExtensions, MarkdownNode, TextView, markdown_ast};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The language a formula's block is fenced with.
const LANGUAGE: &str = "math";
/// The longest formula drawn; a longer one is shown as its source.
const LONGEST: usize = 4_000;
/// The longest formula made into characters in a sentence.
const LONGEST_INLINE: usize = 300;
/// The most lines one formula is looked for over.
const MOST_LINES: usize = 200;
/// The largest formula drawn, in ems, whatever it asks for.
const LARGEST: f64 = 400.;
/// What an em is on screen, beside prose of 14.
const EM: f64 = 17.;
/// Drawings kept before all are let go.
const KEPT: usize = 300;
/// What the formula's own colour is written as in a drawing.
const INK: &str = "rgba(1,2,3,1)";

/// Whether formulas are drawn, as the reader set it. One for the program: every
/// view of markdown asks.
static DRAWN: AtomicBool = AtomicBool::new(true);

/// Draw formulas from now on, or leave them as they are written.
pub fn set_drawn(drawn: bool) {
    DRAWN.store(drawn, Ordering::Relaxed);
}

/// What writes formulas as [`extensions`] draws them, if the reader wants them
/// drawn.
pub fn writer() -> Option<ginka_view::transcript::Formulas> {
    DRAWN.load(Ordering::Relaxed).then_some(prepared)
}

/// A view of `markdown` with its formulas drawn, if the reader wants them.
pub fn view(id: impl Into<ElementId>, markdown: &str) -> TextView {
    let text = shown(markdown).into_owned();
    TextView::markdown(id, text).markdown_extensions(extensions())
}

/// `markdown` with its formulas as [`extensions`] draws them, if the reader
/// wants them drawn.
pub fn shown(markdown: &str) -> Cow<'_, str> {
    writer().map_or(Cow::Borrowed(markdown), |write| write(markdown))
}

/// `markdown` with its formulas as the view can show them. Code is left alone.
pub fn prepared(markdown: &str) -> Cow<'_, str> {
    if !(markdown.contains('$') || markdown.contains("\\(") || markdown.contains("\\[")) {
        return Cow::Borrowed(markdown);
    }
    let lines: Vec<&str> = markdown.split_inclusive('\n').collect();
    let mut out = String::with_capacity(markdown.len() + 64);
    let mut fence: Option<&str> = None;
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        let trimmed = line.trim();
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|mark| trimmed.starts_with(mark));
        if fence.is_some() || marker.is_some() {
            match (fence, marker) {
                (Some(open), Some(mark)) if open == mark => fence = None,
                (None, mark) => fence = mark,
                _ => {}
            }
            out.push_str(line);
            at += 1;
        } else if let Some((formula, taken)) = block(&lines[at..]) {
            let indent = &line[..line.len() - line.trim_start().len()];
            out.push_str(&format!("{indent}```{LANGUAGE}\n"));
            for line in formula.lines() {
                out.push_str(&format!("{indent}{}\n", line.trim()));
            }
            out.push_str(&format!("{indent}```\n"));
            at += taken;
        } else {
            sentence(line, &mut out);
            at += 1;
        }
    }
    Cow::Owned(out)
}

/// The formula that has the first of `lines` and maybe more to itself, and how
/// many it takes.
fn block(lines: &[&str]) -> Option<(String, usize)> {
    let first = lines.first()?.trim();
    let (rest, close) = match first.strip_prefix("$$") {
        Some(rest) => (rest, "$$"),
        None => (first.strip_prefix("\\[")?, "\\]"),
    };
    let mut formula = String::new();
    for (index, line) in lines.iter().take(MOST_LINES).enumerate() {
        let line = if index == 0 { rest } else { line.trim() };
        // Blank lines end a paragraph, and TeX refuses them.
        if index > 0 && line.is_empty() {
            return None;
        }
        if let Some((last, after)) = line.split_once(close) {
            formula.push_str(last);
            let whole = after.is_empty() && !formula.trim().is_empty() && !formula.contains("```");
            return whole.then(|| (formula.trim().to_string(), index + 1));
        }
        formula.push_str(line);
        formula.push('\n');
    }
    None
}

/// Write `line` with the formulas in it as characters, or as code where there
/// are none for one.
fn sentence(line: &str, out: &mut String) {
    let mut at = 0;
    while let Some(c) = line[at..].chars().next() {
        let rest = &line[at..];
        if c == '`' {
            // A code span ends at as many ticks as it began with.
            let ticks = rest.len() - rest.trim_start_matches('`').len();
            let end = code_end(&rest[ticks..], ticks).map_or(ticks, |end| ticks + end);
            out.push_str(&rest[..end]);
            at += end;
            continue;
        }
        if let Some((formula, taken)) = inline(line, at) {
            match characters(formula) {
                Some(text) => out.push_str(&escaped(&text)),
                None if formula.contains('`') => out.push_str(&rest[..taken]),
                None => out.push_str(&format!("`{}`", formula.trim())),
            }
            at += taken;
            continue;
        }
        // What is escaped is taken with its backslash.
        let mut length = c.len_utf8();
        if c == '\\' {
            length += rest[1..].chars().next().map_or(0, char::len_utf8);
        }
        out.push_str(&rest[..length]);
        at += length;
    }
}

fn code_end(rest: &str, ticks: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(found) = rest[at..].find('`') {
        let start = at + found;
        let run = rest[start..].len() - rest[start..].trim_start_matches('`').len();
        if run == ticks {
            return Some(start + run);
        }
        at = start + run;
    }
    None
}

/// The formula starting at `at` in `line`, and how far it goes with its marks.
///
/// A dollar sign is mostly money or a shell variable, so a pair counts only
/// where it hugs what is inside and no word or number touches it outside.
fn inline(line: &str, at: usize) -> Option<(&str, usize)> {
    let rest = &line[at..];
    if let Some(inside) = rest.strip_prefix("\\(") {
        let end = inside.find("\\)")?;
        return Some((&inside[..end], end + 4));
    }
    for mark in ["$$", "$"] {
        let Some(inside) = rest.strip_prefix(mark) else {
            continue;
        };
        if line[..at].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '$') {
            return None;
        }
        let end = closing(inside, mark)?;
        let formula = &inside[..end];
        let after = inside[end + mark.len()..].chars().next();
        let hugs = !formula.is_empty()
            && !formula.starts_with(char::is_whitespace)
            && !formula.ends_with(char::is_whitespace);
        let apart = !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '$');
        // `$HOME:$PATH/$` and the like: a path is not a formula.
        return (hugs && apart && !formula.ends_with(['/', ':', '(']))
            .then_some((formula, end + 2 * mark.len()));
    }
    None
}

fn closing(inside: &str, mark: &str) -> Option<usize> {
    let mut escaped = false;
    for (at, c) in inside.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '`' {
            return None;
        } else if inside[at..].starts_with(mark) {
            return Some(at);
        }
    }
    None
}

/// `text` so that markdown shows it as it is.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if "\\`*_[]<>|~#$&!".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `formula` in the characters Unicode has for it, and `None` where it needs
/// to be typeset or is not understood.
pub fn characters(formula: &str) -> Option<String> {
    if formula.len() > LONGEST_INLINE {
        return None;
    }
    let mut reader = Reader {
        rest: formula.trim(),
        depth: 0,
    };
    let text = reader.sequence(false)?;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

struct Reader<'a> {
    rest: &'a str,
    depth: usize,
}

impl Reader<'_> {
    fn next(&mut self) -> Option<char> {
        let c = self.rest.chars().next()?;
        self.rest = &self.rest[c.len_utf8()..];
        Some(c)
    }

    /// Everything up to the end, or to the brace that ends a group.
    fn sequence(&mut self, group: bool) -> Option<String> {
        self.depth += 1;
        if self.depth > 20 {
            return None;
        }
        let mut out = String::new();
        loop {
            match self.next() {
                None if group => return None,
                None => break,
                Some('}') if group => break,
                Some('}' | '&' | '%' | '#') => return None,
                Some('{') => out.push_str(&self.sequence(true)?),
                Some('^') => {
                    let raised = self.argument()?;
                    out.push_str(&script(&raised, true));
                }
                Some('_') => {
                    let lowered = self.argument()?;
                    out.push_str(&script(&lowered, false));
                }
                Some('\\') => out.push_str(&self.command()?),
                Some('~') => out.push(' '),
                Some('\'') => out.push('′'),
                Some('-') => out.push('−'),
                Some(c) => out.push(c),
            }
        }
        self.depth -= 1;
        Some(out)
    }

    /// What a command or a script applies to: a group, a command or a letter.
    fn argument(&mut self) -> Option<String> {
        self.rest = self.rest.trim_start();
        self.depth += 1;
        if self.depth > 20 {
            return None;
        }
        let argument = match self.next()? {
            '{' => self.sequence(true),
            '\\' => self.command(),
            '}' | '^' | '_' => None,
            '-' => Some("−".into()),
            c => Some(c.to_string()),
        };
        self.depth -= 1;
        argument
    }

    /// A group taken as it is written, for words.
    fn words(&mut self) -> Option<String> {
        self.rest = self.rest.trim_start().strip_prefix('{')?;
        let (words, rest) = self.rest.split_once('}')?;
        self.rest = rest;
        (!words.contains(['\\', '{', '$'])).then(|| words.to_string())
    }

    fn command(&mut self) -> Option<String> {
        let letters = self
            .rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(self.rest.len());
        if letters == 0 {
            return Some(match self.next()? {
                c @ ('{' | '}' | '$' | '%' | '#' | '&' | '_') => c.into(),
                '|' => "‖".into(),
                ',' | ';' | ':' | ' ' | '>' => " ".into(),
                '!' => String::new(),
                _ => return None,
            });
        }
        let (name, rest) = self.rest.split_at(letters);
        self.rest = rest;
        if let Some(symbol) = symbol(name) {
            return Some(symbol.into());
        }
        if FUNCTIONS.contains(&name) {
            let apart = self
                .rest
                .starts_with(|c: char| c == '\\' || c.is_alphanumeric());
            return Some(format!("{name}{}", if apart { " " } else { "" }));
        }
        match name {
            "frac" | "dfrac" | "tfrac" => {
                let (over, under) = (self.argument()?, self.argument()?);
                // Not a slash, which would make a path of it.
                Some(format!("{}∕{}", one(&over), one(&under)))
            }
            "sqrt" => {
                let root = match self.rest.strip_prefix('[') {
                    Some(rest) => {
                        let (root, rest) = rest.split_once(']')?;
                        self.rest = rest;
                        raised(root)?
                    }
                    None => String::new(),
                };
                Some(format!("{root}√{}", one(&self.argument()?)))
            }
            "text" | "textrm" | "textbf" | "textit" | "mbox" | "operatorname" => self.words(),
            "mathrm" | "mathbf" | "mathit" | "mathsf" | "mathtt" | "mathcal" | "boldsymbol"
            | "bm" | "displaystyle" | "textstyle" => match name.ends_with("style") {
                true => Some(String::new()),
                false => self.argument(),
            },
            "mathbb" => match self.argument()?.as_str() {
                "R" => Some("ℝ".into()),
                "N" => Some("ℕ".into()),
                "Z" => Some("ℤ".into()),
                "Q" => Some("ℚ".into()),
                "C" => Some("ℂ".into()),
                "P" => Some("ℙ".into()),
                "E" => Some("𝔼".into()),
                _ => None,
            },
            "left" | "right" | "big" | "Big" | "bigl" | "bigr" | "Bigl" | "Bigr" => {
                // A full stop stands for no bracket.
                self.rest = self.rest.strip_prefix('.').unwrap_or(self.rest);
                Some(String::new())
            }
            "hat" | "bar" | "overline" | "vec" | "tilde" | "dot" | "ddot" => {
                let mark = match name {
                    "hat" => '\u{302}',
                    "bar" | "overline" => '\u{304}',
                    "vec" => '\u{20d7}',
                    "tilde" => '\u{303}',
                    "dot" => '\u{307}',
                    _ => '\u{308}',
                };
                let under = self.argument()?;
                (under.chars().count() == 1).then(|| format!("{under}{mark}"))
            }
            "pmod" => Some(format!("(mod {})", self.argument()?)),
            _ => None,
        }
    }
}

/// `text` as one thing, in brackets where it is a sum or a product.
fn one(text: &str) -> String {
    let text = text.trim();
    let single = text.chars().all(|c| {
        c.is_alphanumeric() || "′∞√".contains(c) || SUPERSCRIPTS.iter().any(|(_, s)| *s == c)
    });
    match single {
        true => text.into(),
        false => format!("({text})"),
    }
}

fn script(text: &str, up: bool) -> String {
    let text = text.trim();
    if up && matches!(text, "′" | "″" | "∗" | "*" | "°" | "∘") {
        return if text == "∘" {
            "°".into()
        } else {
            text.into()
        };
    }
    if let Some(small) = if up { raised(text) } else { lowered(text) } {
        return small;
    }
    let mark = if up { '^' } else { '_' };
    match text.chars().count() {
        1 => format!("{mark}{text}"),
        _ => format!("{mark}({text})"),
    }
}

fn raised(text: &str) -> Option<String> {
    small(text, SUPERSCRIPTS)
}

fn lowered(text: &str) -> Option<String> {
    small(text, SUBSCRIPTS)
}

fn small(text: &str, with: &[(char, char)]) -> Option<String> {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| with.iter().find(|(from, _)| *from == c).map(|(_, to)| *to))
        .collect()
}

#[rustfmt::skip]
const SUPERSCRIPTS: &[(char, char)] = &[
    ('0', '⁰'), ('1', '¹'), ('2', '²'), ('3', '³'), ('4', '⁴'), ('5', '⁵'), ('6', '⁶'),
    ('7', '⁷'), ('8', '⁸'), ('9', '⁹'), ('+', '⁺'), ('−', '⁻'), ('=', '⁼'), ('(', '⁽'),
    (')', '⁾'), ('a', 'ᵃ'), ('b', 'ᵇ'), ('c', 'ᶜ'), ('d', 'ᵈ'), ('e', 'ᵉ'), ('i', 'ⁱ'),
    ('j', 'ʲ'), ('k', 'ᵏ'), ('m', 'ᵐ'), ('n', 'ⁿ'), ('p', 'ᵖ'), ('r', 'ʳ'), ('s', 'ˢ'),
    ('t', 'ᵗ'), ('x', 'ˣ'), ('y', 'ʸ'), ('T', 'ᵀ'),
];

#[rustfmt::skip]
const SUBSCRIPTS: &[(char, char)] = &[
    ('0', '₀'), ('1', '₁'), ('2', '₂'), ('3', '₃'), ('4', '₄'), ('5', '₅'), ('6', '₆'),
    ('7', '₇'), ('8', '₈'), ('9', '₉'), ('+', '₊'), ('−', '₋'), ('=', '₌'), ('(', '₍'),
    (')', '₎'), ('a', 'ₐ'), ('e', 'ₑ'), ('i', 'ᵢ'), ('j', 'ⱼ'), ('k', 'ₖ'), ('m', 'ₘ'),
    ('n', 'ₙ'), ('p', 'ₚ'), ('r', 'ᵣ'), ('s', 'ₛ'), ('t', 'ₜ'), ('x', 'ₓ'),
];

#[rustfmt::skip]
const FUNCTIONS: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh",
    "tanh", "log", "ln", "lg", "exp", "min", "max", "sup", "inf", "lim", "det", "dim", "ker",
    "gcd", "deg", "arg", "Pr",
];

#[rustfmt::skip]
fn symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "alpha" => "α", "beta" => "β", "gamma" => "γ", "delta" => "δ",
        "epsilon" | "varepsilon" => "ε", "zeta" => "ζ", "eta" => "η",
        "theta" | "vartheta" => "θ", "iota" => "ι", "kappa" => "κ", "lambda" => "λ",
        "mu" => "μ", "nu" => "ν", "xi" => "ξ", "pi" => "π", "rho" => "ρ", "sigma" => "σ",
        "tau" => "τ", "upsilon" => "υ", "phi" | "varphi" => "φ", "chi" => "χ", "psi" => "ψ",
        "omega" => "ω", "Gamma" => "Γ", "Delta" => "Δ", "Theta" => "Θ", "Lambda" => "Λ",
        "Xi" => "Ξ", "Pi" => "Π", "Sigma" => "Σ", "Phi" => "Φ", "Psi" => "Ψ", "Omega" => "Ω",
        "times" => "×", "cdot" => "·", "div" => "÷", "pm" => "±", "mp" => "∓", "ast" => "∗",
        "circ" => "∘", "oplus" => "⊕", "otimes" => "⊗",
        "le" | "leq" => "≤", "ge" | "geq" => "≥", "ne" | "neq" => "≠", "lt" => "<", "gt" => ">",
        "ll" => "≪", "gg" => "≫", "approx" => "≈", "equiv" => "≡", "sim" => "∼", "simeq" => "≃",
        "cong" => "≅", "propto" => "∝", "mid" => "∣", "nmid" => "∤", "parallel" => "∥",
        "perp" => "⊥", "in" => "∈", "notin" => "∉", "ni" => "∋", "subset" => "⊂",
        "subseteq" => "⊆", "supset" => "⊃", "supseteq" => "⊇", "cup" => "∪", "cap" => "∩",
        "setminus" => "∖", "emptyset" | "varnothing" => "∅", "forall" => "∀", "exists" => "∃",
        "neg" | "lnot" => "¬", "land" | "wedge" => "∧", "lor" | "vee" => "∨",
        "to" | "rightarrow" => "→", "leftarrow" | "gets" => "←", "leftrightarrow" => "↔",
        "Rightarrow" | "implies" => "⇒", "Leftarrow" => "⇐",
        "Leftrightarrow" | "iff" => "⇔", "mapsto" => "↦", "uparrow" => "↑", "downarrow" => "↓",
        "infty" => "∞", "partial" => "∂", "nabla" => "∇", "sum" => "∑", "prod" => "∏",
        "int" => "∫", "oint" => "∮", "ell" => "ℓ", "hbar" => "ℏ", "prime" => "′", "angle" => "∠",
        "triangle" => "△", "therefore" => "∴", "because" => "∵",
        "ldots" | "dots" | "cdots" => "…", "langle" => "⟨", "rangle" => "⟩",
        "lfloor" => "⌊", "rfloor" => "⌋", "lceil" => "⌈", "rceil" => "⌉",
        "lvert" | "rvert" | "vert" => "|", "lVert" | "rVert" | "Vert" => "‖",
        "quad" | "qquad" => " ", "bmod" | "mod" => " mod ",
        _ => return None,
    })
}

/// A formula typeset, and how large it is to be shown.
struct Typeset {
    drawing: String,
    width: f64,
    height: f64,
}

/// Typeset `formula`, or `None` where it cannot be.
fn typeset(formula: &str) -> Option<Typeset> {
    use ratex_types::{color::Color, math_style::MathStyle};
    if formula.len() > LONGEST {
        return None;
    }
    // It parses whatever an agent wrote; a fault in it must cost the formula
    // and not the window.
    std::panic::catch_unwind(|| {
        let parsed = ratex_parser::parser::parse(formula).ok()?;
        let options = ratex_layout::LayoutOptions::default()
            .with_style(MathStyle::Display)
            .with_color(Color::rgb(1. / 255., 2. / 255., 3. / 255.));
        let list = ratex_layout::to_display_list(&ratex_layout::layout(&parsed, &options));
        let (width, height) = (list.width, list.height + list.depth);
        let fits = |size: f64| size.is_finite() && size > 0. && size <= LARGEST;
        if !fits(width) || !fits(height) {
            return None;
        }
        let padding = 2.;
        let drawing = ratex_svg::render_to_svg(
            &list,
            &ratex_svg::SvgOptions {
                font_size: EM,
                padding,
                stroke_width: 1.,
                embed_glyphs: true,
                font_dir: String::new(),
            },
        );
        // GPUI makes a picture of twice the size a drawing says. In whole
        // pixels, each of the screen's is exactly two or one of them; anything
        // between loses the thin lines, and a plus-minus reads as a T.
        let width = (width * EM + 2. * padding).ceil();
        let height = (height * EM + 2. * padding).ceil();
        let (_, body) = drawing.split_once('>')?;
        Some(Typeset {
            drawing: format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\" \
                 width=\"{width}\" height=\"{height}\">{body}"
            ),
            width,
            height,
        })
    })
    .ok()
    .flatten()
}

/// The view's extension that draws formulas.
pub fn extensions() -> MarkdownExtensions {
    static EXTENSIONS: OnceLock<MarkdownExtensions> = OnceLock::new();
    EXTENSIONS
        .get_or_init(|| {
            MarkdownExtensions::default()
                .block_parser(|node, _| {
                    let markdown_ast::Node::Code(code) = node else {
                        return None;
                    };
                    if code.lang.as_deref() != Some(LANGUAGE) {
                        return None;
                    }
                    // One that cannot be typeset stays a block of code.
                    let drawn = typeset(&code.value)?;
                    Some(
                        MarkdownNode::new(LANGUAGE, drawn)
                            .text(code.value.clone())
                            .markdown(format!("$$\n{}\n$$", code.value)),
                    )
                })
                .block_renderer(LANGUAGE, |node, _, cx| drawn(node, cx))
        })
        .clone()
}

fn drawn(node: &MarkdownNode, cx: &mut App) -> impl IntoElement + use<> {
    let formula = node.data::<Typeset>();
    div()
        .id(gpui::SharedString::from(format!("math:{}", node.as_text())))
        .w_full()
        .py(px(4.))
        .overflow_x_scroll()
        .children(formula.map(|formula| {
            img(coloured(&formula.drawing, cx.theme().foreground))
                .flex_shrink_0()
                .w(px(formula.width as f32))
                .h(px(formula.height as f32))
        }))
}

/// `drawing` in the ink of the theme. Kept, because the view asks every frame.
fn coloured(drawing: &str, ink: Hsla) -> Arc<Image> {
    type Drawings = HashMap<(String, String), Arc<Image>>;
    static DRAWINGS: OnceLock<Mutex<Drawings>> = OnceLock::new();
    let ink = ink.to_rgb();
    let channel = |value: f32| (value * 255.).round() as u8;
    let ink = format!(
        "rgba({},{},{},{})",
        channel(ink.r),
        channel(ink.g),
        channel(ink.b),
        ink.a
    );
    let mut drawings = DRAWINGS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let key = (drawing.to_string(), ink);
    if let Some(known) = drawings.get(&key) {
        return known.clone();
    }
    if drawings.len() >= KEPT {
        drawings.clear();
    }
    let bytes = drawing.replace(INK, &key.1).into_bytes();
    let image = Arc::new(Image::from_bytes(ImageFormat::Svg, bytes));
    drawings.insert(key, image.clone());
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_formula_of_its_own_becomes_a_block_however_it_is_written() {
        for written in [
            "$$x^2$$",
            "$$\nx^2\n$$",
            "\\[x^2\\]",
            "\\[\nx^2\n\\]",
            "$$ x^2\n$$",
        ] {
            assert_eq!(
                prepared(&format!("So\n{written}\nholds")),
                "So\n```math\nx^2\n```\nholds",
                "{written}"
            );
        }
        assert_eq!(
            prepared("- a\n  $$\n  a\n  b\n  $$\n"),
            "- a\n  ```math\n  a\n  b\n  ```\n"
        );
        for other in ["$$\nx", "$$\n\nx\n$$", "$$$$"] {
            assert!(!prepared(other).contains("```"), "{other}");
        }
    }

    #[test]
    fn money_variables_and_code_are_not_formulas() {
        for text in [
            "It costs $5 and then $10.",
            "from $5-$10 a month",
            "echo $HOME and $PATH",
            "$HOME/$USER or $A:$B",
            "`$x^2$` and ``a ` $y$``",
            "```sh\n$x$ $$\n```\n",
            "US$5 or A$6$",
            "\\$x\\$",
            "a ( b ) [c](d)",
        ] {
            assert_eq!(prepared(text), text);
        }
    }

    #[test]
    fn a_formula_in_a_sentence_is_read_as_characters() {
        assert_eq!(
            prepared("Takes $O(n^2)$ where \\(n \\ge 10\\), と$x_1$。"),
            "Takes O(n²) where n ≥ 10, とx₁。"
        );
        assert_eq!(prepared("$a * b$"), "a \\* b");
        assert_eq!(
            prepared("see $\\begin{matrix}a\\end{matrix}$"),
            "see `\\begin{matrix}a\\end{matrix}`"
        );
    }

    #[test]
    fn tex_has_characters_or_says_it_has_none() {
        for (tex, text) in [
            ("\\alpha + \\beta \\leq \\pi", "α + β ≤ π"),
            ("\\frac{a+b}{2}", "(a+b)∕2"),
            ("\\sqrt{2}", "√2"),
            ("\\sqrt[3]{x+1}", "³√(x+1)"),
            ("e^{-x^2}", "e^(−x²)"),
            ("e^{i\\pi}", "e^(iπ)"),
            ("x_{i,j}", "x_(i,j)"),
            ("2^{10}", "2¹⁰"),
            ("\\sum_{i=1}^{n} i", "∑ᵢ₌₁ⁿ i"),
            ("\\log n", "log n"),
            ("\\sin\\theta", "sin θ"),
            ("\\mathbb{R}^n", "ℝⁿ"),
            ("\\text{if } x \\in A", "if x ∈ A"),
            ("90^\\circ", "90°"),
            ("\\left( x \\right)", "( x )"),
            ("\\hat{x}", "x\u{302}"),
            ("f'(x)", "f′(x)"),
        ] {
            assert_eq!(characters(tex).as_deref(), Some(text), "{tex}");
        }
        for tex in ["\\unknown", "{x", "x}", "a & b", "\\hat{ab}", "x^", ""] {
            assert_eq!(characters(tex), None, "{tex}");
        }
        assert_eq!(characters(&"{".repeat(200)), None);
        assert_eq!(characters(&"x^".repeat(140)), None);
    }

    #[test]
    fn a_formula_is_typeset_in_its_own_ink_or_left_as_source() {
        let drawn = typeset("x = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}").unwrap();
        assert!(drawn.drawing.contains(INK));
        assert!(!drawn.drawing.contains("<text"));
        assert!(drawn.width > drawn.height);
        for bad in [
            "\\frac{1}{".to_string(),
            "\\nothing".into(),
            "\\def\\a{\\a\\a}\\a".into(),
            "{".repeat(3_000),
            "\\rule{900em}{1em}".into(),
            "x".repeat(LONGEST + 1),
        ] {
            assert!(typeset(&bad).is_none(), "{}", &bad[..bad.len().min(20)]);
        }
    }
}
