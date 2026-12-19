// LibriSync - Audible Library Sync for Mobile
// Copyright (C) 2025 Henning Berge
//
// This program is a Rust port of Libation (https://github.com/rmcrackan/Libation)
// Original work Copyright (C) Libation contributors
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.

//! Plain-text helpers shared by every store.
//!
//! Direct port of Libation's `HtmlText.ToPlainText`
//! Reference: references/Libation/Source/AudibleUtilities/HtmlText.cs (bc72aad3, 09be09bd, 272241be)
//!
//! Stores hand out descriptions as HTML. Nothing downstream renders markup (the library
//! list, file tags, `desc.txt`, the OPF), so it is flattened once, at import, instead of
//! being carried around and stripped at each use.

/// Flatten an HTML fragment to plain text, paragraphs joined by a single `\n` (what
/// Audible itself embeds in the description tags of its `.aaxc` files, and upstream's
/// default). See [`html_to_plain_text_with`].
pub fn html_to_plain_text(html: &str) -> String {
    html_to_plain_text_with(html, "\n")
}

/// Flatten an HTML fragment to plain text, joining paragraphs with `paragraph_separator`
/// (`"\n\n"` keeps a blank line between them).
///
/// Block boundaries (`<br>`, `<p>`, `<div>`, `<li>`, `<tr>`, `<blockquote>`, `<h1>`–`<h6>`)
/// become paragraph breaks, every other tag is dropped, comments and `<script>`/`<style>`
/// contents go with their tags, entities are decoded (the HTML 4 named set, as .NET's
/// `WebUtility.HtmlDecode` does, and numeric ones), each line is trimmed and blank lines
/// are removed. A `>` inside a quoted attribute value doesn't end its tag.
///
/// Text without a `<` is only entity-decoded and trimmed: running unmarked text through
/// the tag stripper buys nothing and risks a stray `<` eating the rest of a sentence. A
/// `<` that doesn't start a tag (`3 < 4`) is kept as text.
///
/// Control characters never come out, whether written raw or as an entity (`&#0;`), apart
/// from the line breaks (and tabs of unmarked text) the result is made of.
pub fn html_to_plain_text_with(html: &str, paragraph_separator: &str) -> String {
    if html.trim().is_empty() {
        return String::new();
    }
    if !html.contains('<') {
        return without_controls(&decode_entities(html)).trim().to_string();
    }

    let stripped = strip_tags(html);
    without_controls(&decode_entities(&stripped))
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(paragraph_separator)
}

/// An account id as it may appear in a log, a sync report or an error message: enough to
/// tell accounts apart, not enough to identify the person (Libation 742e58d2, 625c0f23:
/// `Account.MaskedLogEntry`). Account ids are often email addresses (Audible, Libro.fm,
/// Audiobooks.com) or a provider-namespaced id (`chirp:<user id>`).
///
/// - an email keeps only the first character of its local part and of its domain, and the
///   top-level domain: `john.doe@example.com` → `j***@e***.com`;
/// - a `provider:` namespace is kept and the rest masked: `chirp:12345678` → `chirp:1***8`;
/// - anything else keeps its first and last character: `amzn1.account.XYZ` → `a***Z`
///   (only the first, for 4 characters or fewer);
/// - an empty or blank id is `[empty]`.
pub fn mask_account_id(account_id: &str) -> String {
    let id = account_id.trim();
    if id.is_empty() {
        return "[empty]".to_string();
    }
    if let Some((local, domain)) = id.rsplit_once('@') {
        let (host, tld) = match domain.rsplit_once('.') {
            Some((host, tld)) if !host.is_empty() && !tld.is_empty() => (host, Some(tld)),
            _ => (domain, None),
        };
        let mut masked = format!("{}@{}", mask_first(local), mask_first(host));
        if let Some(tld) = tld {
            masked.push('.');
            masked.push_str(tld);
        }
        return masked;
    }
    if let Some((namespace, rest)) = id.split_once(':') {
        let is_namespace = !namespace.is_empty()
            && namespace.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if is_namespace && !rest.is_empty() {
            return format!("{namespace}:{}", mask_part(rest));
        }
    }
    mask_part(id)
}

/// First and last character around `***`; only the first when 4 characters or fewer.
fn mask_part(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    match chars.as_slice() {
        [] => "***".to_string(),
        [first, .., last] if chars.len() > 4 => format!("{first}***{last}"),
        [first, ..] => format!("{first}***"),
    }
}

/// The first character and `***`.
fn mask_first(text: &str) -> String {
    match text.chars().next() {
        Some(first) => format!("{first}***"),
        None => "***".to_string(),
    }
}

/// Remove tags, leaving `\n` at block boundaries. In markup a raw line break is just
/// whitespace; only tags break lines.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        push_as_whitespace(&mut out, &rest[..lt]);
        let after = &rest[lt + 1..];

        if let Some(comment) = after.strip_prefix("!--") {
            // An unterminated comment hides the rest, as it does in a browser.
            rest = comment.find("-->").map_or("", |end| &comment[end + 3..]);
            continue;
        }

        let looks_like_tag =
            after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/' || c == '!');
        let Some(gt) = tag_end(after).filter(|_| looks_like_tag) else {
            out.push('<');
            rest = after;
            continue;
        };

        let closing = after.starts_with('/');
        let name: String = after[..gt]
            .trim_start_matches('/')
            .trim_start()
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        if is_block_boundary(&name) {
            out.push('\n');
        }
        rest = &after[gt + 1..];

        if !closing && matches!(name.as_str(), "script" | "style") {
            // Their content is code, not text: skip to the closing tag.
            let close = format!("</{name}");
            rest = match rest.to_ascii_lowercase().find(&close) {
                Some(at) => {
                    let tail = &rest[at..];
                    tail.find('>').map_or("", |gt| &tail[gt + 1..])
                }
                None => "",
            };
        }
    }
    push_as_whitespace(&mut out, rest);
    out
}

/// Where the tag that `after` (the text following a `<`) starts ends: the first `>`
/// outside a quoted attribute value. Unbalanced quotes fall back to the first `>`.
fn tag_end(after: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in after.char_indices() {
        match (quote, c) {
            (None, '>') => return Some(i),
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            _ => {}
        }
    }
    after.find('>')
}

fn push_as_whitespace(out: &mut String, text: &str) {
    out.extend(
        text.chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c }),
    );
}

fn is_block_boundary(tag: &str) -> bool {
    matches!(
        tag,
        "br" | "p" | "div" | "li" | "tr" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
    )
}

/// Drop control characters other than line breaks and tabs.
fn without_controls(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
        .collect()
}

/// Decode named entities (the HTML 4 set plus `&apos;`) and numeric ones. Anything
/// unrecognised is left as written.
fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let decoded = after
            .find(';')
            .filter(|semi| (1..=10).contains(semi))
            .and_then(|semi| {
                let entity = &after[..semi];
                let c = match entity.strip_prefix('#') {
                    Some(number) => numeric_entity(number),
                    None => named_entity(entity),
                };
                c.map(|c| (c, semi))
            });
        match decoded {
            Some((c, semi)) => {
                out.push(c);
                rest = &after[semi + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A numeric character reference (`#8212` / `#x2014`, without the `#`), decoded as the
/// HTML spec does: NUL, surrogates and out-of-range values become U+FFFD, 0x80–0x9F are
/// read as Windows-1252 (how `&#146;` for an apostrophe gets written), and whitespace
/// controls become a space. Any other control character decodes to nothing usable and
/// is dropped later.
fn numeric_entity(number: &str) -> Option<char> {
    let value = match number.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => number.parse::<u32>().ok()?,
    };
    if (0x80..=0x9F).contains(&value) {
        return Some(windows_1252(value).unwrap_or('\u{FFFD}'));
    }
    Some(match value {
        0 => '\u{FFFD}',
        0x09 | 0x0A | 0x0D => ' ',
        _ => char::from_u32(value).unwrap_or('\u{FFFD}'),
    })
}

fn windows_1252(byte: u32) -> Option<char> {
    let c = match byte {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        _ => return None,
    };
    Some(c)
}

/// Latin-1 entity names, U+00A0 to U+00FF in order.
const LATIN_1: [&str; 96] = [
    "nbsp", "iexcl", "cent", "pound", "curren", "yen", "brvbar", "sect", "uml", "copy", "ordf",
    "laquo", "not", "shy", "reg", "macr", "deg", "plusmn", "sup2", "sup3", "acute", "micro",
    "para", "middot", "cedil", "sup1", "ordm", "raquo", "frac14", "frac12", "frac34", "iquest",
    "Agrave", "Aacute", "Acirc", "Atilde", "Auml", "Aring", "AElig", "Ccedil", "Egrave",
    "Eacute", "Ecirc", "Euml", "Igrave", "Iacute", "Icirc", "Iuml", "ETH", "Ntilde", "Ograve",
    "Oacute", "Ocirc", "Otilde", "Ouml", "times", "Oslash", "Ugrave", "Uacute", "Ucirc", "Uuml",
    "Yacute", "THORN", "szlig", "agrave", "aacute", "acirc", "atilde", "auml", "aring", "aelig",
    "ccedil", "egrave", "eacute", "ecirc", "euml", "igrave", "iacute", "icirc", "iuml", "eth",
    "ntilde", "ograve", "oacute", "ocirc", "otilde", "ouml", "divide", "oslash", "ugrave",
    "uacute", "ucirc", "uuml", "yacute", "thorn", "yuml",
];

/// The rest of HTML 4's named entities (special characters, Greek, symbols), plus
/// XHTML's `&apos;`.
const OTHER_ENTITIES: &[(&str, u32)] = &[
    ("quot", 34), ("amp", 38), ("apos", 39), ("lt", 60), ("gt", 62),
    ("OElig", 338), ("oelig", 339), ("Scaron", 352), ("scaron", 353), ("Yuml", 376),
    ("fnof", 402), ("circ", 710), ("tilde", 732),
    ("Alpha", 913), ("Beta", 914), ("Gamma", 915), ("Delta", 916), ("Epsilon", 917),
    ("Zeta", 918), ("Eta", 919), ("Theta", 920), ("Iota", 921), ("Kappa", 922),
    ("Lambda", 923), ("Mu", 924), ("Nu", 925), ("Xi", 926), ("Omicron", 927), ("Pi", 928),
    ("Rho", 929), ("Sigma", 931), ("Tau", 932), ("Upsilon", 933), ("Phi", 934), ("Chi", 935),
    ("Psi", 936), ("Omega", 937),
    ("alpha", 945), ("beta", 946), ("gamma", 947), ("delta", 948), ("epsilon", 949),
    ("zeta", 950), ("eta", 951), ("theta", 952), ("iota", 953), ("kappa", 954),
    ("lambda", 955), ("mu", 956), ("nu", 957), ("xi", 958), ("omicron", 959), ("pi", 960),
    ("rho", 961), ("sigmaf", 962), ("sigma", 963), ("tau", 964), ("upsilon", 965),
    ("phi", 966), ("chi", 967), ("psi", 968), ("omega", 969), ("thetasym", 977),
    ("upsih", 978), ("piv", 982),
    ("ensp", 8194), ("emsp", 8195), ("thinsp", 8201), ("zwnj", 8204), ("zwj", 8205),
    ("lrm", 8206), ("rlm", 8207), ("ndash", 8211), ("mdash", 8212), ("lsquo", 8216),
    ("rsquo", 8217), ("sbquo", 8218), ("ldquo", 8220), ("rdquo", 8221), ("bdquo", 8222),
    ("dagger", 8224), ("Dagger", 8225), ("bull", 8226), ("hellip", 8230), ("permil", 8240),
    ("prime", 8242), ("Prime", 8243), ("lsaquo", 8249), ("rsaquo", 8250), ("oline", 8254),
    ("frasl", 8260), ("euro", 8364), ("image", 8465), ("weierp", 8472), ("real", 8476),
    ("trade", 8482), ("alefsym", 8501),
    ("larr", 8592), ("uarr", 8593), ("rarr", 8594), ("darr", 8595), ("harr", 8596),
    ("crarr", 8629), ("lArr", 8656), ("uArr", 8657), ("rArr", 8658), ("dArr", 8659),
    ("hArr", 8660),
    ("forall", 8704), ("part", 8706), ("exist", 8707), ("empty", 8709), ("nabla", 8711),
    ("isin", 8712), ("notin", 8713), ("ni", 8715), ("prod", 8719), ("sum", 8721),
    ("minus", 8722), ("lowast", 8727), ("radic", 8730), ("prop", 8733), ("infin", 8734),
    ("ang", 8736), ("and", 8743), ("or", 8744), ("cap", 8745), ("cup", 8746), ("int", 8747),
    ("there4", 8756), ("sim", 8764), ("cong", 8773), ("asymp", 8776), ("ne", 8800),
    ("equiv", 8801), ("le", 8804), ("ge", 8805), ("sub", 8834), ("sup", 8835),
    ("nsub", 8836), ("sube", 8838), ("supe", 8839), ("oplus", 8853), ("otimes", 8855),
    ("perp", 8869), ("sdot", 8901), ("lceil", 8968), ("rceil", 8969), ("lfloor", 8970),
    ("rfloor", 8971), ("lang", 9001), ("rang", 9002), ("loz", 9674), ("spades", 9824),
    ("clubs", 9827), ("hearts", 9829), ("diams", 9830),
];

/// A named entity (case-sensitive, as in HTML: `&Eacute;` is not `&eacute;`).
fn named_entity(name: &str) -> Option<char> {
    if name == "nbsp" {
        // A non-breaking space is a space in plain text.
        return Some(' ');
    }
    if let Some(i) = LATIN_1.iter().position(|n| *n == name) {
        return char::from_u32(0xA0 + i as u32);
    }
    OTHER_ENTITIES
        .iter()
        .find(|(n, _)| *n == name)
        .and_then(|(_, code)| char::from_u32(*code))
}

#[cfg(test)]
mod tests {
    use super::{html_to_plain_text, html_to_plain_text_with, mask_account_id};

    #[test]
    fn account_ids_are_masked() {
        assert_eq!(mask_account_id("john.doe@example.com"), "j***@e***.com");
        assert_eq!(mask_account_id(" Shared@Example.co.uk "), "S***@E***.uk");
        assert_eq!(mask_account_id("a@b"), "a***@b***");
        assert_eq!(mask_account_id("chirp:12345678"), "chirp:1***8");
        assert_eq!(mask_account_id("chirp:42"), "chirp:4***");
        assert_eq!(mask_account_id("amzn1.account.XYZ"), "a***Z");
        assert_eq!(mask_account_id("acct"), "a***");
        assert_eq!(mask_account_id("   "), "[empty]");
        assert_eq!(mask_account_id("jöhn@exämple.de"), "j***@e***.de", "not byte-sliced");
        for private in ["john.doe@example.com", "chirp:12345678", "amzn1.account.XYZ"] {
            assert!(!mask_account_id(private).contains(&private[1..private.len() - 1]));
        }
    }

    #[test]
    fn audible_paragraphs_become_lines() {
        assert_eq!(
            html_to_plain_text("<p><b>A thriller.</b></p><p>It&rsquo;s   great &amp; long.</p>"),
            "A thriller.\nIt\u{2019}s great & long."
        );
    }

    /// Upstream's own cases (PlainTextDescriptionTests.cs).
    #[test]
    fn upstreams_cases() {
        for (html, expected) in [
            ("", ""),
            ("   ", ""),
            ("Already plain text.", "Already plain text."),
            ("  Padded plain text.  ", "Padded plain text."),
            ("<p>One paragraph.</p>", "One paragraph."),
            ("<p>First.</p> <p>Second.</p>", "First.\nSecond."),
            ("<p>First.</p><p>Second.</p>", "First.\nSecond."),
            ("<p><b>Bold</b> and <i>italic</i>.</p>", "Bold and italic."),
            ("Line one.<br>Line two.", "Line one.\nLine two."),
            ("Line one.<br />Line two.", "Line one.\nLine two."),
            ("<ul><li>One</li><li>Two</li></ul>", "One\nTwo"),
            ("<p>Tom &amp; Jerry</p>", "Tom & Jerry"),
            ("<p>&#169;2024 Someone</p>", "\u{a9}2024 Someone"),
            ("<p>Blank</p><p></p><p>lines dropped</p>", "Blank\nlines dropped"),
            ("5 > 3 and 2 < 4", "5 > 3 and 2 < 4"),
            ("Tom &amp; Jerry", "Tom & Jerry"),
        ] {
            assert_eq!(html_to_plain_text(html), expected, "{html:?}");
        }
        assert_eq!(
            html_to_plain_text_with("<p>First.</p> <p>Second.</p>", "\r\n\r\n"),
            "First.\r\n\r\nSecond."
        );
    }

    #[test]
    fn a_separator_can_keep_blank_lines_between_paragraphs() {
        // LibriVox's shape, and what its own stripper produced before.
        assert_eq!(
            html_to_plain_text_with(
                "Letters &amp; more.<br /><br />Read by <i>K</i> &#8212; ok",
                "\n\n"
            ),
            "Letters & more.\n\nRead by K \u{2014} ok"
        );
    }

    #[test]
    fn line_breaks_count_as_paragraphs_and_blank_lines_collapse() {
        assert_eq!(
            html_to_plain_text("Letters &amp; more.<br /><br />Read by <i>K</i> &#8212; ok"),
            "Letters & more.\nRead by K \u{2014} ok"
        );
    }

    #[test]
    fn raw_newlines_inside_markup_are_whitespace() {
        assert_eq!(
            html_to_plain_text("<p>A long\nsentence</p>"),
            "A long sentence"
        );
    }

    #[test]
    fn unmarked_text_is_only_decoded_and_trimmed() {
        assert_eq!(
            html_to_plain_text("  Fish &amp; chips\nline two "),
            "Fish & chips\nline two"
        );
    }

    #[test]
    fn a_stray_angle_bracket_or_unknown_entity_is_kept() {
        assert_eq!(
            html_to_plain_text("<p>3 < 4 &nope; end</p>"),
            "3 < 4 &nope; end"
        );
        assert_eq!(html_to_plain_text("<p>a & b; c</p>"), "a & b; c");
    }

    #[test]
    fn the_named_entities_in_practice_decode() {
        assert_eq!(
            html_to_plain_text(
                "<p>Caf&eacute; &Uuml;ber &euro;5 &hellip; &mdash; &laquo;x&raquo; &szlig;&ntilde; &frac12; &deg; &bull; &trade;</p>"
            ),
            "Caf\u{e9} \u{dc}ber \u{20ac}5 \u{2026} \u{2014} \u{ab}x\u{bb} \u{df}\u{f1} \u{bd} \u{b0} \u{2022} \u{2122}"
        );
        assert_eq!(html_to_plain_text("&Eacute;t&eacute; &yuml;"), "\u{c9}t\u{e9} \u{ff}");
        assert_eq!(html_to_plain_text("&EACUTE;"), "&EACUTE;", "names are case-sensitive");
    }

    #[test]
    fn numeric_entities_never_produce_control_characters() {
        assert_eq!(html_to_plain_text("a&#0;b"), "a\u{FFFD}b");
        assert_eq!(html_to_plain_text("a&#1;b&#x7F;c&#x1b;d"), "abcd");
        assert_eq!(html_to_plain_text("<p>a&#10;b&#9;c</p>"), "a b c");
        assert_eq!(html_to_plain_text("it&#146;s &#151; ok"), "it\u{2019}s \u{2014} ok");
        assert_eq!(html_to_plain_text("&#xD800;&#1114112;"), "\u{FFFD}\u{FFFD}");
        assert_eq!(html_to_plain_text("raw\u{0}nul<b></b>"), "rawnul");
    }

    #[test]
    fn comments_scripts_and_quoted_angle_brackets_leak_nothing() {
        assert_eq!(
            html_to_plain_text("<p>Before<!-- a > b <p> c -->after</p>"),
            "Beforeafter"
        );
        assert_eq!(
            html_to_plain_text(r#"<a title="x > y" href='a>b'>Link</a> text"#),
            "Link text"
        );
        assert_eq!(
            html_to_plain_text("<style>p > b { x: 1 }</style><p>Shown</p><script>if (a < b) {}</script>"),
            "Shown"
        );
        assert_eq!(html_to_plain_text("<p>Kept</p><!-- never closed > <p>gone"), "Kept");
    }
}
