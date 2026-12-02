//! Text in an SVG picture: a deck whose picture is only an `asvg:svgBlip` (an empty `a:blip`, no
//! PNG fallback), with labels in families the player doesn't have, as PowerPoint's SVG export
//! writes them.

use std::io::{Cursor, Read, Write};

use super::*;

/// The picture: a dark panel with white labels in a missing family (regular and light), a
/// rotated label in Aptos, and the transparent searchable copies PowerPoint writes over letters
/// it drew as paths.
pub(crate) const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="800" height="400" overflow="hidden"><g><rect x="0" y="0" width="800" height="400" fill="#1F3A5F"/><path d="M40 300 L200 300 L200 340 L40 340 Z" fill="#E07A2E"/><text fill="#FFFFFF" fill-opacity="1" font-family="TT Commons,TT Commons_MSFontService,sans-serif" font-style="normal" font-variant="normal" font-weight="400" font-stretch="normal" font-size="48" text-anchor="start" direction="ltr" writing-mode="lr-tb" unicode-bidi="normal" text-decoration="none" transform="translate(40 90)">Cape Pack</text><text fill="#FFFFFF" fill-opacity="1" font-family="TT Commons Light,TT Commons Light_MSFontService,sans-serif" font-style="normal" font-weight="300" font-size="40" transform="translate(40 180)">Option 1</text><text fill="#FFFFFF" fill-opacity="1" font-family="Aptos,Aptos_MSFontService,sans-serif" font-style="normal" font-weight="400" font-size="36" transform="matrix(0.823741 0.566966 -0.566966 0.823741 480 120)">Preflight</text><text fill="#FFFFFF" fill-opacity="0" font-family="Arial,Arial_MSFontService,sans-serif" font-style="normal" font-weight="400" font-size="48" transform="translate(600 360)">C</text></g></svg>"##;

/// `svg` with its `<text>` elements taken out.
fn without_text(svg: &str) -> String {
    let mut out = String::new();
    let mut rest = svg;
    while let Some(start) = rest.find("<text") {
        out.push_str(&rest[..start]);
        let end = rest[start..].find("</text>").map_or(rest.len(), |e| start + e + "</text>".len());
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// A one-slide deck whose picture fills most of the slide and is only `svg`.
pub(crate) fn deck(svg: &str) -> Vec<u8> {
    let p = deckcraft_model::defaults::new_presentation(None);
    let bytes = deckcraft_pptx::export(&p).expect("export");
    let pic = r#"<p:pic><p:nvPicPr><p:cNvPr id="90" name="Graphic 1"/><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip><a:extLst><a:ext uri="{96DAC541-7B7A-43D3-8B79-37D633B846F1}"><asvg:svgBlip xmlns:asvg="http://schemas.microsoft.com/office/drawing/2016/SVG/main" r:embed="rIdSvg"/></a:ext></a:extLst></a:blip><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr><a:xfrm><a:off x="762000" y="381000"/><a:ext cx="10668000" cy="5334000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#;
    let rel = r#"<Relationship Id="rIdSvg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/image90.svg"/>"#;
    let mut z = zip::ZipArchive::new(Cursor::new(bytes)).expect("zip");
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let o = zip::write::SimpleFileOptions::default();
    for i in 0..z.len() {
        let mut f = z.by_index(i).expect("entry");
        let name = f.name().to_string();
        let mut d = vec![];
        f.read_to_end(&mut d).expect("read");
        let text = |d: Vec<u8>| String::from_utf8(d).expect("utf8");
        if name == "ppt/slides/slide1.xml" {
            d = text(d).replacen("</p:spTree>", &format!("{pic}</p:spTree>"), 1).into_bytes();
        } else if name == "ppt/slides/_rels/slide1.xml.rels" {
            d = text(d).replacen("</Relationships>", &format!("{rel}</Relationships>"), 1).into_bytes();
        } else if name == "[Content_Types].xml" {
            let xml = text(d);
            d = if xml.contains(r#"Extension="svg""#) {
                xml
            } else {
                xml.replacen("<Default ", r#"<Default Extension="svg" ContentType="image/svg+xml"/><Default "#, 1)
            }
            .into_bytes();
        }
        out.start_file(name, o).expect("start");
        out.write_all(&d).expect("write");
    }
    out.start_file("ppt/media/image90.svg", o).expect("start");
    out.write_all(svg.as_bytes()).expect("write");
    out.finish().expect("finish").into_inner()
}

/// The first frame at `width`.
fn still(bytes: &[u8], width: u32) -> Frame {
    let mut p = Player::open(bytes).expect("open");
    p.resize(width);
    p.frame(0.0).frame.expect("a frame")
}

/// Near-white pixels: the labels (the panel is dark blue, the bar orange, the slide white
/// around the picture, so only the picture's area is counted).
fn white_in_picture(f: &Frame) -> usize {
    let (w, h) = (f.width as usize, f.height as usize);
    // The picture is at 0.0625..0.9375 across and 0.0625..0.8125 down (inset a little).
    let (x0, x1, y0, y1) = (w * 8 / 100, w * 92 / 100, h * 8 / 100, h * 80 / 100);
    let mut n = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = (y * w + x) * 4;
            if f.rgba.get(i..i + 3).is_some_and(|p| p.iter().all(|c| *c > 200)) {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn a_picture_that_is_only_an_svg_blip_draws_its_text() {
    let with = still(&deck(SVG), 640);
    let without = still(&deck(&without_text(SVG)), 640);
    assert_eq!(white_in_picture(&without), 0, "the panel without its labels has no white");
    let n = white_in_picture(&with);
    assert!(n > 1500, "{n} white pixels: the labels are not drawn");
}

#[test]
fn the_families_svg_text_uses_are_requested_like_slide_texts() {
    let p = Player::open(&deck(SVG)).expect("open");
    let base = Player::open(&deck(&without_text(SVG))).expect("open").font_requests();
    let added: Vec<FontRequest> = p.font_requests().into_iter().filter(|r| !base.contains(r)).collect();
    let got: Vec<(&str, u16, bool)> = added.iter().map(|r| (r.family.as_str(), r.weight, r.italic)).collect();
    // Present on a machine with them (a desktop with Aptos installed asks for less).
    for want in [("TT Commons", 400, false), ("TT Commons Light", 300, false)] {
        assert!(got.contains(&want), "{want:?} not in {got:?}");
    }
    assert!(!got.iter().any(|(f, ..)| f.eq_ignore_ascii_case("Arial")), "transparent text asks for nothing: {got:?}");
    let commons = added.iter().find(|r| r.family == "TT Commons").expect("TT Commons");
    assert_eq!(commons.candidates, ["TT Commons", "Arimo"], "a sans-serif stand-in");
    if let Some(aptos) = added.iter().find(|r| r.family == "Aptos") {
        assert_eq!(aptos.candidates.get(1).map(String::as_str), Some("Inter"));
    }
}
