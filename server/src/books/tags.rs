//! Markup taken apart without changing a byte: every piece is a slice, and all
//! of them together are the text again.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Text,
    Open,
    /// `<br/>`
    Empty,
    Close,
    /// Comments, declarations, CDATA.
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct Piece<'a> {
    pub kind: Kind,
    /// A tag's name without its prefix.
    pub name: &'a str,
    pub text: &'a str,
}

impl<'a> Piece<'a> {
    pub fn is(&self, kind: Kind, name: &str) -> bool {
        self.kind == kind && self.name.eq_ignore_ascii_case(name)
    }

    /// What stands before the name: "opf:" in `<opf:meta>`.
    pub fn prefix(&self) -> &'a str {
        let tag = self.text.trim_start_matches(['<', '/']);
        &tag[..tag.find(self.name).unwrap_or(0)]
    }

    /// A tag's attribute, decoded.
    pub fn attr(&self, name: &str) -> Option<String> {
        let d = crate::dom::parse_xml(self.text);
        let tag = d.children(0).next()?;
        d.attr(tag, name).map(str::to_string)
    }
}

pub struct Pieces<'a> {
    rest: &'a str,
    /// Inside an element whose content is no markup.
    raw: Option<&'a str>,
}

pub fn pieces(text: &str) -> Pieces<'_> {
    Pieces { rest: text, raw: None }
}

impl<'a> Iterator for Pieces<'a> {
    type Item = Piece<'a>;

    fn next(&mut self) -> Option<Piece<'a>> {
        let rest = self.rest;
        if rest.is_empty() {
            return None;
        }
        let until = |mark: &str| rest.find(mark).map_or(rest.len(), |i| i + mark.len());
        let named = |from: usize| {
            let name = &rest[from..];
            let name =
                &name[..name.find(|c: char| c.is_whitespace() || "/><=".contains(c)).unwrap_or(name.len())];
            name.rsplit(':').next().unwrap_or(name)
        };
        let letter =
            |at: usize| rest.as_bytes().get(at).is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_');
        let (kind, name, end) = if let Some(name) = self.raw.take() {
            (Kind::Text, "", closing(rest, name))
        } else if !rest.starts_with('<') {
            (Kind::Text, "", rest.find('<').unwrap_or(rest.len()))
        } else if rest.starts_with("<!--") {
            (Kind::Other, "", until("-->"))
        } else if rest.starts_with("<![CDATA[") {
            (Kind::Other, "", until("]]>"))
        } else if rest.starts_with("<?") {
            (Kind::Other, "", until("?>"))
        } else if rest.starts_with("<!") {
            // A document type may hold a part in brackets.
            let inner = rest
                .find('[')
                .filter(|n| !rest[..*n].contains('>'))
                .and_then(|_| rest.find(']'))
                .unwrap_or(0);
            (Kind::Other, "", rest[inner..].find('>').map_or(rest.len(), |i| inner + i + 1))
        } else if rest.starts_with("</") && letter(2) {
            (Kind::Close, named(2), until(">"))
        } else if letter(1) {
            let name = named(1);
            let mut quote = 0;
            let end = rest.bytes().position(|b| {
                match b {
                    b'"' | b'\'' if quote == 0 => quote = b,
                    _ if b == quote => quote = 0,
                    _ => {}
                }
                b == b'>' && quote == 0
            });
            let end = end.map_or(rest.len(), |i| i + 1);
            let empty = rest[..end].ends_with("/>");
            if !empty && ["script", "style"].iter().any(|r| name.eq_ignore_ascii_case(r)) {
                self.raw = Some(name);
            }
            (if empty { Kind::Empty } else { Kind::Open }, name, end)
        } else {
            (Kind::Text, "", rest[1..].find('<').map_or(rest.len(), |i| i + 1))
        };
        self.rest = &rest[end..];
        Some(Piece { kind, name, text: &rest[..end] })
    }
}

/// Where `</name` begins.
fn closing(text: &str, name: &str) -> usize {
    let mut from = 0;
    while let Some(at) = text[from..].find("</") {
        let after = &text.as_bytes()[from + at + 2..];
        if after.get(..name.len()).is_some_and(|n| n.eq_ignore_ascii_case(name.as_bytes())) {
            return from + at;
        }
        from += at + 2;
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_lost() {
        let text = "<?xml version='1.0'?><!DOCTYPE a [<!ENTITY b '>'>]><a b='>'>x < y<!-- <b> --><o:c/><br>\
                    <script>if (a</b/.test(c)) d();</script><![CDATA[<e>]]></a><f";
        let all: Vec<Piece> = pieces(text).collect();
        assert_eq!(all.iter().map(|p| p.text).collect::<String>(), text);
        let tags: Vec<(Kind, &str)> =
            all.iter().filter(|p| !p.name.is_empty()).map(|p| (p.kind, p.name)).collect();
        use Kind::*;
        let want = [
            (Open, "a"),
            (Empty, "c"),
            (Open, "br"),
            (Open, "script"),
            (Close, "script"),
            (Close, "a"),
            (Open, "f"),
        ];
        assert_eq!(tags, want);
        assert_eq!(all[2].attr("b").as_deref(), Some(">"));
        assert!(all.iter().filter_map(|p| p.attr("x")).next().is_none());
        for odd in ["<", "</", "<!", "<!-", "a<", "<a b=\"", "<style>x", "&<é>"] {
            assert_eq!(pieces(odd).map(|p| p.text).collect::<String>(), odd);
        }
    }
}
