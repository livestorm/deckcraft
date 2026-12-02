//! `<text>` in SVG pictures, drawn with the faces `deckcraft-fonts` holds, resolved as slide text
//! resolves them.
//!
//! usvg asks for a face per span ([`select`]) and for characters the face lacks ([`fallback`]).
//! Neither reads a font file: the faces come from [`FontDb::global`] (craft-fonts, the deck's
//! embedded fonts, fonts the browser player fetched, and on the desktop the installed ones) and
//! are handed to usvg's database as shared bytes, only the ones a picture uses.
//!
//! A family list (`TT Commons,TT Commons_MSFontService,sans-serif`) resolves to the first family
//! that is available or has an open stand-in, PowerPoint's `_MSFontService` copies folded into
//! the family; a generic keyword to the family browsers default to (sans-serif: Arial, which
//! draws as Liberation Sans or Arimo). A list with neither draws as slide text draws its first
//! family when that is missing ([`FontDb::document_face`]).
//!
//! The work is bounded: a picture with more `<text>` elements or characters than the caps, or a
//! longer element, has its text left out (its shapes still draw), and the spans laid out per
//! picture are capped so that `<use>` copies of a text can't multiply the layout work past about
//! [`MAX_LAID_OUT`] characters.

use std::cell::RefCell;
use std::sync::Arc;

use deckcraft_fonts::request::{Category, css_generic, strip_font_service};
use deckcraft_fonts::{FontDb, FontFace, substitutes};
use resvg::usvg::{self, FontFamily, FontStyle, fontdb};

/// Most `<text>` elements a picture may have for its text to be drawn.
pub(crate) const MAX_TEXT_ELEMENTS: usize = 4096;
/// Most bytes of character data inside `<text>` elements (markup not counted).
pub(crate) const MAX_TEXT_BYTES: usize = 128 << 10;
/// Most bytes of character data in one `<text>` element: usvg lays a line out in time that grows
/// with the square of its length (8,000 characters take about 0.1 s natively).
pub(crate) const MAX_ELEMENT_BYTES: usize = 4 << 10;
/// About the most characters laid out for one picture (labels take about 8 µs a character
/// natively).
pub(crate) const MAX_LAID_OUT: usize = 256 << 10;
/// Most faces chosen for spans, and for characters a span's face lacks, per picture.
const MAX_SELECTIONS: u32 = 8192;
const MAX_FALLBACKS: u32 = 8192;

/// The text a document holds, from its markup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextLoad {
    /// `<text>` elements.
    pub elements: usize,
    /// Bytes of character data inside them.
    pub bytes: usize,
    /// The most bytes of character data in one of them.
    pub longest: usize,
    /// Their character data refers to an entity the document declares, which can expand to any
    /// length: the counts above don't bound it.
    pub entities: bool,
}

impl TextLoad {
    /// Spans that may be laid out: none past the caps, else as many as keep the characters laid
    /// out under [`MAX_LAID_OUT`] even if every span were the longest element (`<use>` lays a
    /// text out again for each copy).
    fn selections(self) -> u32 {
        if self.entities || self.elements > MAX_TEXT_ELEMENTS || self.bytes > MAX_TEXT_BYTES || self.longest > MAX_ELEMENT_BYTES {
            return 0;
        }
        let per = MAX_LAID_OUT / self.longest.max(1);
        u32::try_from(per).unwrap_or(u32::MAX).clamp(1, MAX_SELECTIONS)
    }
}

/// Count the `<text>` elements of `xml` and the character data inside them, without parsing it:
/// comments and CDATA are skipped and counted as usvg reads them, and a namespace prefix
/// (`svg:text`) is allowed.
pub(crate) fn scan(xml: &[u8]) -> TextLoad {
    let mut load = TextLoad::default();
    let (mut depth, mut current, mut i) = (0usize, 0usize, 0usize);
    let count = |n: usize, depth: usize, current: &mut usize, load: &mut TextLoad| {
        if depth > 0 {
            load.bytes = load.bytes.saturating_add(n);
            *current = current.saturating_add(n);
        }
    };
    while i < xml.len() {
        let rest = &xml[i..];
        if rest.first() != Some(&b'<') {
            let n = rest.iter().position(|b| *b == b'<').unwrap_or(rest.len());
            count(n, depth, &mut current, &mut load);
            if depth > 0 && declared_entity(&rest[..n]) {
                load.entities = true;
            }
            i += n;
            continue;
        }
        if rest.starts_with(b"<!--") {
            i = find(xml, i + 4, b"-->").map_or(xml.len(), |e| e + 3);
            continue;
        }
        if rest.starts_with(b"<![CDATA[") {
            let end = find(xml, i + 9, b"]]>").unwrap_or(xml.len());
            count(end.saturating_sub(i + 9), depth, &mut current, &mut load);
            i = end.saturating_add(3);
            continue;
        }
        let close = rest.get(1) == Some(&b'/');
        let name_start = i + if close { 2 } else { 1 };
        let name_end = xml
            .get(name_start..)
            .and_then(|r| r.iter().position(|b| b.is_ascii_whitespace() || matches!(b, b'>' | b'/')))
            .map_or(xml.len(), |p| name_start + p);
        let name = xml.get(name_start..name_end).unwrap_or_default();
        let local = name.rsplit(|b| *b == b':').next().unwrap_or(name);
        let end = tag_end(xml, name_end);
        let is_text = local == b"text";
        if is_text && close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                load.longest = load.longest.max(current);
            }
        } else if is_text {
            load.elements += 1;
            let empty = end.checked_sub(2).and_then(|p| xml.get(p)) == Some(&b'/');
            if !empty {
                if depth == 0 {
                    current = 0;
                }
                depth += 1;
            }
        }
        i = end;
    }
    load.longest = load.longest.max(current);
    load
}

/// Character data refers to an entity other than the predefined five and character references.
fn declared_entity(data: &[u8]) -> bool {
    data.iter().enumerate().filter(|(_, b)| **b == b'&').any(|(i, _)| {
        let rest = data.get(i + 1..).unwrap_or_default();
        !(rest.starts_with(b"#") || [&b"amp;"[..], b"lt;", b"gt;", b"quot;", b"apos;"].iter().any(|p| rest.starts_with(p)))
    })
}

/// Just past the `>` ending a tag whose attributes start at `from` (quoted `>` skipped).
fn tag_end(xml: &[u8], from: usize) -> usize {
    let mut quote = None;
    let mut i = from;
    while let Some(&c) = xml.get(i) {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => return i + 1,
            None => {}
        }
        i += 1;
    }
    xml.len()
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| from + p)
}

/// What a parse on this thread may still do with text.
struct State {
    selections: u32,
    fallbacks: u32,
    /// Lay text out with this face whatever it asks for: a scan for the families text uses
    /// ([`tree_fonts`]), which needs the spans, not their glyphs.
    stand_in: Option<Arc<FontFace>>,
    /// The faces handed to usvg, to find a span's face again for its fallbacks.
    faces: Vec<Arc<FontFace>>,
}

std::thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Text is drawn while this lives (on this thread, for parses within the caps of `load`).
pub(crate) struct Session(());

impl Session {
    pub(crate) fn begin(load: TextLoad) -> Session {
        Session::with(load, None)
    }

    fn with(load: TextLoad, stand_in: Option<Arc<FontFace>>) -> Session {
        let selections = load.selections();
        if selections == 0 {
            log::warn!("SVG text left out: {} text elements, {} bytes of text, {} in the longest", load.elements, load.bytes, load.longest);
        }
        STATE.with(|s| *s.borrow_mut() = Some(State { selections, fallbacks: MAX_FALLBACKS, stand_in, faces: Vec::new() }));
        Session(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        STATE.with(|s| *s.borrow_mut() = None);
    }
}

/// An SVG drawn inside the picture (a data-URL `<image>`) shares the picture's budget, within its
/// own caps.
pub(crate) fn nested(load: TextLoad) {
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            st.selections = st.selections.min(load.selections());
        }
    });
}

/// usvg's font resolver: [`select`] and [`fallback`].
pub(crate) fn resolver() -> usvg::FontResolver<'static> {
    usvg::FontResolver { select_font: Box::new(select), select_fallback: Box::new(fallback) }
}

/// Spend one of the parse's `pick`; false when there is no parse or none is left.
fn spend(pick: fn(&mut State) -> &mut u32) -> bool {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let Some(st) = s.as_mut() else { return false };
        let left = pick(st);
        if *left == 0 {
            return false;
        }
        *left -= 1;
        true
    })
}

fn select(font: &usvg::Font, db: &mut Arc<fontdb::Database>) -> Option<fontdb::ID> {
    if !spend(|s| &mut s.selections) {
        return None;
    }
    let stand_in = STATE.with(|s| s.borrow().as_ref().and_then(|st| st.stand_in.clone()));
    let face = stand_in.unwrap_or_else(|| resolve(font.families(), style_name(font)));
    load(&face, db)
}

fn fallback(c: char, used: &[fontdb::ID], db: &mut Arc<fontdb::Database>) -> Option<fontdb::ID> {
    if !spend(|s| &mut s.fallbacks) {
        return None;
    }
    let base = used.first().and_then(|id| face_of(*id, db))?;
    let style = if base.italic {
        if base.weight >= 600.0 { "Bold Italic" } else { "Italic" }
    } else if base.weight >= 600.0 {
        "Bold"
    } else {
        "Regular"
    };
    let face = FontDb::global().cascade(&[c], std::slice::from_ref(&base), style);
    if !face.covers(c) {
        return None;
    }
    let id = load(&face, db)?;
    // usvg tries the next fallback when this one was used already: none is better than a loop.
    (!used.contains(&id)).then_some(id)
}

/// The style name `deckcraft-fonts` looks faces up by, as slide and metafile text name them.
fn style_name(font: &usvg::Font) -> &'static str {
    let italic = font.style() != FontStyle::Normal;
    match (font.weight() >= 600, italic) {
        (true, true) => "Bold Italic",
        (true, false) => "Bold",
        (false, true) => "Italic",
        (false, false) => "Regular",
    }
}

/// A `font-family` entry: a family by name, or the family a generic keyword draws as.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Name {
    Family(String),
    Generic(Category),
}

/// The entries of a `font-family` list, `_MSFontService` copies folded into their family and
/// repeats left out.
pub(crate) fn names(families: &[FontFamily]) -> Vec<Name> {
    let mut out: Vec<Name> = Vec::new();
    for f in families {
        let name = match f {
            FontFamily::Serif => Name::Generic(Category::Serif),
            FontFamily::Monospace => Name::Generic(Category::Mono),
            FontFamily::SansSerif | FontFamily::Cursive | FontFamily::Fantasy => Name::Generic(Category::Sans),
            FontFamily::Named(s) => {
                let s = strip_font_service(s.trim().trim_matches(|c| c == '"' || c == '\''));
                if s.is_empty() {
                    continue;
                }
                match css_generic(s) {
                    Some(c) => Name::Generic(c),
                    None => Name::Family(s.to_string()),
                }
            }
        };
        let seen = out.iter().any(|o| match (o, &name) {
            (Name::Family(a), Name::Family(b)) => a.eq_ignore_ascii_case(b),
            (a, b) => a == b,
        });
        if !seen {
            out.push(name);
        }
    }
    out
}

/// The family a `font-family` list draws as: the first family that is available or has an open
/// stand-in, or the family the first generic keyword draws as, whichever comes first; with
/// neither, the first family (drawn as slide text draws a missing family).
pub(crate) fn family_for(names: &[Name]) -> String {
    let db = FontDb::global();
    for n in names {
        match n {
            Name::Generic(c) => return c.css_default_family().to_string(),
            Name::Family(f) if db.has_family(f) || !substitutes(f).is_empty() => return f.clone(),
            Name::Family(_) => {}
        }
    }
    names
        .iter()
        .find_map(|n| match n {
            Name::Family(f) => Some(f.clone()),
            Name::Generic(_) => None,
        })
        // usvg names the default family (Times New Roman) when the document names none.
        .unwrap_or_else(|| Category::Serif.css_default_family().to_string())
}

fn resolve(families: &[FontFamily], style: &str) -> Arc<FontFace> {
    FontDb::global().document_face(&family_for(&names(families)), style)
}

/// `face` in usvg's database, added (with the rest of its file) the first time.
fn load(face: &Arc<FontFace>, db: &mut Arc<fontdb::Database>) -> Option<fontdb::ID> {
    let index = face.index();
    let same = |info: &fontdb::FaceInfo| info.index == index && source_ptr(&info.source) == face.data().as_ptr();
    let found = db.faces().find(|info| same(info)).map(|info| info.id);
    let id = match found {
        Some(id) => id,
        None => {
            let ids = Arc::make_mut(db).load_font_source(fontdb::Source::Binary(face.shared_data()));
            ids.into_iter().find(|id| db.face(*id).is_some_and(|info| info.index == index))?
        }
    };
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut()
            && !st.faces.iter().any(|f| f.id() == face.id())
        {
            st.faces.push(face.clone());
        }
    });
    Some(id)
}

/// The face usvg's `id` was loaded from.
fn face_of(id: fontdb::ID, db: &fontdb::Database) -> Option<Arc<FontFace>> {
    let info = db.face(id)?;
    let ptr = source_ptr(&info.source);
    STATE.with(|s| s.borrow().as_ref()?.faces.iter().find(|f| f.index() == info.index && f.data().as_ptr() == ptr).cloned())
}

/// Where a font source's bytes are (null for a file, which is never loaded here).
fn source_ptr(source: &fontdb::Source) -> *const u8 {
    #[allow(unreachable_patterns, reason = "fontdb's file sources exist only with its `fs` feature, off here")]
    match source {
        fontdb::Source::Binary(b) => (**b).as_ref().as_ptr(),
        _ => std::ptr::null(),
    }
}

/// A family text in a picture is drawn in, for the browser player to fetch.
#[derive(Clone, Debug, PartialEq)]
pub struct TextFont {
    /// The family to fetch, as text resolves it: the first one named, `_MSFontService` folded
    /// in, or the family a generic draws as when the list names none.
    pub family: String,
    /// The kind of face the list's first generic keyword asks for, if it names one.
    pub generic: Option<Category>,
    pub bold: bool,
    pub italic: bool,
    /// The characters drawn in it, without repeats.
    pub chars: String,
}

/// Most characters kept per family in [`TextFont::chars`]: enough to tell its scripts.
const MAX_CHARS: usize = 512;

/// The families the visible text of `tree` is in (text with no fill and no stroke, or a fill and
/// stroke that are fully transparent, as the searchable copies PowerPoint writes over its own
/// outlines, is left out).
pub(crate) fn tree_fonts(tree: &usvg::Tree) -> Vec<TextFont> {
    let mut out = Vec::new();
    walk(tree.root(), &mut out);
    out
}

fn walk(group: &usvg::Group, out: &mut Vec<TextFont>) {
    if group.opacity().get() <= 0.0 {
        return;
    }
    for node in group.children() {
        match node {
            usvg::Node::Group(g) => walk(g, out),
            usvg::Node::Text(t) => {
                for chunk in t.chunks() {
                    for span in chunk.spans() {
                        let painted = span.fill().is_some_and(|f| f.opacity().get() > 0.0) || span.stroke().is_some_and(|s| s.opacity().get() > 0.0);
                        if !span.is_visible() || !painted {
                            continue;
                        }
                        let text = chunk.text().get(span.start()..span.end()).unwrap_or_default();
                        add(out, span.font(), text);
                    }
                }
            }
            _ => {}
        }
    }
}

fn add(out: &mut Vec<TextFont>, font: &usvg::Font, text: &str) {
    let names = names(font.families());
    let generic = names.iter().find_map(|n| match n {
        Name::Generic(c) => Some(*c),
        Name::Family(_) => None,
    });
    let family = names
        .iter()
        .find_map(|n| match n {
            Name::Family(f) => Some(f.clone()),
            Name::Generic(_) => None,
        })
        .unwrap_or_else(|| family_for(&names));
    let bold = font.weight() >= 600;
    let italic = font.style() != FontStyle::Normal;
    let i = match out.iter().position(|f: &TextFont| f.family.eq_ignore_ascii_case(&family) && f.bold == bold && f.italic == italic) {
        Some(i) => i,
        None => {
            out.push(TextFont { family, generic, bold, italic, chars: String::new() });
            out.len() - 1
        }
    };
    let Some(entry) = out.get_mut(i) else { return };
    for c in text.chars().filter(|c| !c.is_whitespace()) {
        if entry.chars.chars().count() >= MAX_CHARS {
            break;
        }
        if !entry.chars.contains(c) {
            entry.chars.push(c);
        }
    }
}

/// A [`Session`] that lays every span out in `stand_in`, for [`tree_fonts`].
pub(crate) fn scan_session(load: TextLoad) -> Session {
    Session::with(load, Some(FontDb::global().face(deckcraft_fonts::LAST_RESORT_FAMILY, "Regular")))
}
