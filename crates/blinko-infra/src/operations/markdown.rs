//! Bounded Markdown front matter and source-preserving AST link edits.
use super::*;
use std::{collections::BTreeMap, ops::Range};
pub const MAX_MARKDOWN: usize = 8 * 1024 * 1024;
pub fn split_front_matter(bytes: &[u8]) -> AppResult<(Value, String)> {
    if bytes.len() > MAX_MARKDOWN {
        return Err(invalid("Markdown exceeds 8 MiB"));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| invalid("Markdown must be UTF-8"))?
        .trim_start_matches('\u{feff}');
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().unwrap_or("");
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return Ok((json!({}), text.into()));
    }
    let mut offset = first.len();
    let start = offset;
    let mut end = None;
    for line in lines {
        if offset - start > 65536 {
            return Err(invalid("front matter exceeds 64 KiB"));
        }
        if ["---", "..."].contains(&line.trim_end_matches(['\r', '\n'])) {
            end = Some((offset, offset + line.len()));
            break;
        }
        offset += line.len();
    }
    let (end, body) = end.ok_or_else(|| invalid("unterminated front matter"))?;
    let yaml = &text[start..end];
    use yaml_rust2::scanner::{Scanner, TokenType};
    let mut depth = 0usize;
    let mut tokens = 0;
    for token in Scanner::new(yaml.chars()) {
        tokens += 1;
        if tokens > 8192 {
            return Err(invalid("front matter is too complex"));
        }
        match token.1 {
            TokenType::Alias(_)
            | TokenType::Anchor(_)
            | TokenType::Tag(_, _)
            | TokenType::TagDirective(_, _) => {
                return Err(invalid("YAML aliases, anchors and tags are unsupported"));
            }
            TokenType::BlockSequenceStart
            | TokenType::BlockMappingStart
            | TokenType::FlowSequenceStart
            | TokenType::FlowMappingStart => {
                depth += 1;
                if depth > 32 {
                    return Err(invalid("front matter is too deeply nested"));
                }
            }
            TokenType::BlockEnd | TokenType::FlowSequenceEnd | TokenType::FlowMappingEnd => {
                depth = depth.saturating_sub(1)
            }
            _ => {}
        }
    }
    let docs = yaml_rust2::YamlLoader::load_from_str(yaml)
        .map_err(|_| invalid("invalid or duplicate YAML fields"))?;
    if docs.len() != 1 {
        return Err(invalid("expected one front matter mapping"));
    }
    fn value(y: &yaml_rust2::Yaml) -> AppResult<Value> {
        use yaml_rust2::Yaml;
        Ok(match y {
            Yaml::Null => Value::Null,
            Yaml::Boolean(v) => json!(v),
            Yaml::Integer(v) => json!(v),
            Yaml::Real(v) => serde_json::from_str(v).map_err(|_| invalid("invalid YAML number"))?,
            Yaml::String(v) => json!(v),
            Yaml::Array(v) => Value::Array(v.iter().map(value).collect::<AppResult<_>>()?),
            Yaml::Hash(v) => {
                let mut out = serde_json::Map::new();
                for (k, v) in v {
                    let k = k
                        .as_str()
                        .ok_or_else(|| invalid("YAML keys must be strings"))?;
                    out.insert(k.into(), value(v)?);
                }
                Value::Object(out)
            }
            _ => return Err(invalid("unsupported YAML value")),
        })
    }
    let fields = value(&docs[0])?;
    if !fields.is_object() {
        return Err(invalid("front matter must be a mapping"));
    }
    Ok((fields, text[body..].into()))
}
/// Only AST-recognized links/images are candidates. Edits cover destination source
/// spans, including reference definitions, leaving text/code/titles untouched.
pub fn links(body: &str) -> AppResult<Vec<(Range<usize>, String)>> {
    use pulldown_cmark::{Event, LinkType, Options, Parser, Tag};
    let parser = Parser::new_ext(body, Options::empty());
    let defs = parser
        .reference_definitions()
        .iter()
        .map(|(key, def)| (key.to_owned(), (def.span.clone(), def.dest.to_string())))
        .collect::<BTreeMap<_, _>>();
    let mut result = Vec::new();
    for (event, span) in parser.into_offset_iter() {
        if let Event::Start(
            Tag::Link {
                link_type,
                dest_url,
                id,
                ..
            }
            | Tag::Image {
                link_type,
                dest_url,
                id,
                ..
            },
        ) = event
        {
            if matches!(link_type, LinkType::Autolink | LinkType::Email) {
                result.push((span.start + 1..span.end - 1, dest_url.to_string()));
                continue;
            }
            let (span, dest, reference) = if link_type == LinkType::Inline {
                (span, dest_url.to_string(), false)
            } else if let Some((s, d)) = defs.get(id.as_ref()) {
                (s.clone(), d.clone(), true)
            } else {
                continue;
            };
            let raw = &body[span.clone()];
            let marker = if reference { "]:" } else { "](" };
            let candidates = raw.match_indices(marker).collect::<Vec<_>>();
            if candidates.len() > 64 {
                return Err(invalid("Markdown link syntax is too complex"));
            }
            let mut starts = Vec::new();
            for (pos, _) in candidates {
                let probe = if reference {
                    format!("[portable]:{}", &raw[pos + 2..])
                } else {
                    format!("[portable]{}", &raw[pos + 1..])
                };
                let parser = Parser::new(&probe);
                let valid = if reference {
                    parser
                        .reference_definitions()
                        .get("portable")
                        .is_some_and(|def| def.dest.as_ref() == dest && def.span.end == probe.len())
                } else {
                    parser.into_offset_iter().any(|(event,range)|matches!(event,Event::Start(Tag::Link{dest_url,..}) if dest_url.as_ref()==dest)&&range.start==0&&range.end==probe.len())
                };
                if valid {
                    starts.push(pos + 2);
                }
            }
            if starts.len() != 1 {
                return Err(invalid("ambiguous Markdown link destination"));
            }
            let mut begin = starts[0];
            while raw
                .as_bytes()
                .get(begin)
                .is_some_and(u8::is_ascii_whitespace)
            {
                begin += 1;
            }
            let angle = raw.as_bytes().get(begin) == Some(&b'<');
            if angle {
                begin += 1;
            }
            let mut finish = begin;
            let mut parens = 0usize;
            let mut escaped = false;
            for (offset, ch) in raw[begin..].char_indices() {
                if !escaped
                    && ((angle && ch == '>')
                        || (!angle && (ch.is_whitespace() || (ch == ')' && parens == 0))))
                {
                    break;
                }
                if !escaped && ch == '(' {
                    parens += 1;
                }
                if !escaped && ch == ')' {
                    parens = parens.saturating_sub(1);
                }
                finish = begin + offset + ch.len_utf8();
                escaped = !escaped && ch == '\\';
            }
            if finish > begin {
                result.push((span.start + begin..span.start + finish, dest));
            }
        }
    }
    result.sort_by_key(|(r, _)| r.start);
    result.dedup_by(|a, b| a.0 == b.0);
    Ok(result)
}
pub async fn parse(
    pool: &PgPool,
    bytes: &[u8],
) -> AppResult<blinko_core::domain::operations::PortableBatch> {
    let (mut fields, content) = split_front_matter(bytes)?;
    let f = fields.as_object_mut().expect("mapping checked");
    let mut warnings = vec![];
    let namespace = f
        .remove("source_namespace")
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid("invalid source namespace"))
        })
        .transpose()?
        .unwrap_or_else(|| "markdown:external".into());
    let source_id = f
        .remove("source_id")
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| invalid("invalid source ID"))
        })
        .transpose()?;
    let created = f.remove("created_at");
    let updated = f.remove("updated_at");
    let created = if created.is_some() {
        Some(transfer::normalize_timestamp(pool, created).await?)
    } else {
        None
    };
    let updated = if updated.is_some() {
        Some(transfer::normalize_timestamp(pool, updated).await?)
    } else {
        None
    };
    if created.is_none() || updated.is_none() {
        warnings.push(
            "Markdown has no complete original timestamps; missing times use import time.".into(),
        );
    }
    if let Some(v) = f.remove("format")
        && v != "blinko-markdown-v1"
    {
        return Err(invalid("unsupported Markdown version"));
    }
    let keys = [
        "type",
        "is_archived",
        "is_recycle",
        "is_top",
        "is_reviewed",
        "metadata",
        "sort_order",
    ];
    let mut note = json!({"content":content,"type":1});
    for key in keys {
        if let Some(v) = f.remove(key) {
            note[key] = v;
        }
    }
    if !f.is_empty() {
        warnings.push("Unknown front matter fields preserved in metadata.front_matter.".into());
        let unknown = json!(f);
        let original = note.get("metadata").cloned().unwrap_or(Value::Null);
        note["metadata"] = json!({"original":original,"front_matter":unknown});
    }
    let note: Dto =
        serde_json::from_value(note).map_err(|_| invalid("invalid Markdown note fields"))?;
    let note = from_dto(note);
    let fallback = transfer::normalized(
        namespace.clone(),
        "unidentified".into(),
        created.clone(),
        updated.clone(),
        note.clone(),
    )?
    .source_digest;
    if source_id.is_none() {
        warnings.push("Markdown without source ID uses normalized content identity; changed content is a new source.".into());
    }
    for (_, dest) in links(&note.content)? {
        warnings.push(format!("Unbundled Markdown dependency: {dest}"));
        if warnings.len() >= 24 {
            break;
        }
    }
    let notes = vec![transfer::normalized(
        namespace,
        source_id.unwrap_or(fallback),
        created,
        updated,
        note,
    )?];
    transfer::validate_batch(&notes)?;
    Ok(blinko_core::domain::operations::PortableBatch { notes, warnings })
}
pub const HTML_RESOURCE_ERROR: &str =
    "ZIP does not support raw HTML resource attributes; use Markdown links/images instead.";
/// Detect resource attributes only in AST HTML nodes. Attribute values, Markdown
/// code and HTML comments are not treated as new tags/attributes. This is a
/// fail-closed format guard, never an HTML rewriter or external resource fetcher.
pub fn reject_html_resources(body: &str) -> AppResult<()> {
    use pulldown_cmark::{Event, Parser};
    fn has_resource(raw: &str) -> bool {
        let b = raw.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] != b'<' {
                i += 1;
                continue;
            }
            if raw[i..].starts_with("<!--") {
                if let Some(end) = raw[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
                break;
            }
            i += 1;
            if !b.get(i).is_some_and(u8::is_ascii_alphabetic) {
                continue;
            }
            let tag_start = i;
            while b
                .get(i)
                .is_some_and(|c| c.is_ascii_alphanumeric() || b"-:_".contains(c))
            {
                i += 1;
            }
            let tag = &raw[tag_start..i];
            if tag.eq_ignore_ascii_case("style")
                && (raw[i..].to_ascii_lowercase().contains("url(")
                    || raw[i..].to_ascii_lowercase().contains("@import"))
            {
                return true;
            }
            while i < b.len() && b[i] != b'>' {
                while b
                    .get(i)
                    .is_some_and(|c| c.is_ascii_whitespace() || *c == b'/')
                {
                    i += 1;
                }
                if i >= b.len() || b[i] == b'>' {
                    break;
                }
                let start = i;
                while b
                    .get(i)
                    .is_some_and(|c| !c.is_ascii_whitespace() && !b"=/>'\"".contains(c))
                {
                    i += 1;
                }
                if i == start {
                    i += 1;
                    continue;
                }
                let name = raw[start..i].to_ascii_lowercase();
                if [
                    "src",
                    "href",
                    "srcset",
                    "poster",
                    "data",
                    "background",
                    "action",
                    "formaction",
                    "xlink:href",
                    "srcdoc",
                ]
                .contains(&name.as_str())
                {
                    return true;
                }
                while b.get(i).is_some_and(u8::is_ascii_whitespace) {
                    i += 1;
                }
                if b.get(i) != Some(&b'=') {
                    continue;
                }
                i += 1;
                while b.get(i).is_some_and(u8::is_ascii_whitespace) {
                    i += 1;
                }
                let quote = b.get(i).copied().filter(|c| b"\"'".contains(c));
                if quote.is_some() {
                    i += 1;
                }
                let value_start = i;
                while let Some(c) = b.get(i) {
                    if quote.map_or(c.is_ascii_whitespace() || *c == b'>', |q| *c == q) {
                        break;
                    }
                    i += 1;
                }
                if name == "style" {
                    let value = raw[value_start..i].to_ascii_lowercase();
                    let compact = value
                        .chars()
                        .filter(|c| !c.is_ascii_whitespace())
                        .collect::<String>();
                    if compact.contains("url(") || compact.contains("@import") {
                        return true;
                    }
                }
                if quote.is_some() && i < b.len() {
                    i += 1;
                }
            }
            if i < b.len() {
                i += 1;
            }
        }
        false
    }
    for event in Parser::new(body) {
        if let Event::Html(raw) | Event::InlineHtml(raw) = event
            && has_resource(&raw)
        {
            return Err(invalid(HTML_RESOURCE_ERROR));
        }
    }
    Ok(())
}
pub fn render(note: &Value, body: &str) -> AppResult<Vec<u8>> {
    if body.len() > blinko_core::domain::operations::MAX_NOTE_CONTENT_BYTES {
        return Err(invalid(
            "generated Markdown note body exceeds application 1 MiB limit",
        ));
    }
    let mut fields = note.clone();
    fields
        .as_object_mut()
        .ok_or_else(|| invalid("invalid Markdown note"))?
        .remove("content");
    fields["format"] = json!("blinko-markdown-v1");
    transfer::measure_json(&fields, 65535).map_err(|_| invalid("front matter exceeds 64 KiB"))?;
    // JSON is a YAML 1.2 subset, avoiding ambiguous scalars and preserving metadata.
    let text = format!(
        "---\n{}\n---\n{body}",
        serde_json::to_string(&fields).map_err(|_| invalid("invalid front matter"))?
    );
    if text.len() > MAX_MARKDOWN {
        return Err(invalid("Markdown exceeds 8 MiB"));
    }
    let bytes = text.into_bytes();
    let (parsed, parsed_body) = split_front_matter(&bytes)?;
    if parsed != fields || parsed_body != body {
        return Err(invalid(
            "generated Markdown front matter cannot preserve these fields",
        ));
    }
    Ok(bytes)
}
pub fn rewrite(body: &str, replacements: &BTreeMap<String, String>) -> AppResult<String> {
    rewrite_bounded(body, replacements, usize::MAX)
}
/// Measure the escaped target tokens before allocating the rewritten body. The
/// source is already reader-bounded; repeated short links cannot amplify output
/// past the caller's application limit before it has a chance to validate it.
pub(super) fn rewrite_bounded(
    body: &str,
    replacements: &BTreeMap<String, String>,
    max_bytes: usize,
) -> AppResult<String> {
    // AST destinations have already unescaped Markdown punctuation/entities.
    // Escape these again so suffixes such as #part\) or ?x=&copy; retain their
    // semantic URL in both bare and angle-delimited destination tokens.
    let replacements = replacements
        .iter()
        .map(|(dest, value)| {
            let mut token = String::new();
            for ch in value.chars() {
                // Literal whitespace can terminate bare tokens or angle tokens
                // with line breaks. Entities retain the AST URL's exact value.
                if ch.is_ascii_whitespace() || ch.is_ascii_control() {
                    token.push_str(&format!("&#{};", u32::from(ch)));
                    continue;
                }
                if matches!(ch, '\\' | '(' | ')' | '<' | '>' | '&') {
                    token.push('\\');
                }
                token.push(ch);
            }
            (dest, token)
        })
        .collect::<BTreeMap<_, _>>();
    let edits = links(body)?
        .into_iter()
        .filter_map(|(range, dest)| replacements.get(&dest).map(|value| (range, value)))
        .collect::<Vec<_>>();
    let mut size = body.len();
    for (range, _) in &edits {
        size -= range.len();
    }
    for (_, value) in &edits {
        size = size
            .checked_add(value.len())
            .ok_or_else(|| invalid("rewritten note body exceeds application 1 MiB limit"))?;
        if size > max_bytes {
            return Err(invalid(
                "rewritten note body exceeds application 1 MiB limit",
            ));
        }
    }
    if size > max_bytes {
        return Err(invalid(
            "rewritten note body exceeds application 1 MiB limit",
        ));
    }
    let mut result = String::with_capacity(size);
    let mut previous = 0;
    for (range, value) in edits {
        result.push_str(&body[previous..range.start]);
        result.push_str(value);
        previous = range.end;
    }
    result.push_str(&body[previous..]);
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_markdown_rewrite_preserves_entity_decoded_destination_whitespace() {
        for (entity, whitespace) in [
            ("&#32;", " "),
            ("&#9;", "\t"),
            ("&#10;", "\n"),
            ("&#13;", "\r"),
        ] {
            for body in [
                format!("[chapter](manual.pdf?label=a{entity}b)"),
                format!("[chapter](<manual.pdf?label=a{entity}b>)"),
                format!("[chapter][r]\n\n[r]: manual.pdf?label=a{entity}b\n"),
            ] {
                let original = format!("manual.pdf?label=a{whitespace}b");
                assert_eq!(
                    links(&body).unwrap().len(),
                    1,
                    "fixture must be a valid link: {body}"
                );
                assert_eq!(links(&body).unwrap()[0].1, original);
                let destination = format!("/api/file/图片?label=a{whitespace}b");
                let replacements = BTreeMap::from([(original, destination.clone())]);
                let expected = body.replace("manual.pdf", "/api/file/图片");
                let result = rewrite_bounded(&body, &replacements, expected.len()).unwrap();
                assert_eq!(
                    links(&result).unwrap().len(),
                    1,
                    "rewritten whitespace must remain in one link: {result}"
                );
                assert_eq!(links(&result).unwrap()[0].1, destination);
                assert_eq!(result, expected);
                assert!(rewrite_bounded(&body, &replacements, expected.len() - 1).is_err());
            }
        }
    }
    #[test]
    fn portable_markdown_bounded_rewrite_measures_escaped_utf8_and_reference_tokens() {
        let body = "[inline](a) [ref][r] [again][r]\n\n[r]: <a>\n";
        let destination = "/api/file/图片#part)&copy;";
        let replacements = BTreeMap::from([("a".into(), destination.into())]);
        let expected = "[inline](/api/file/图片#part\\)\\&copy;) [ref][r] [again][r]\n\n[r]: </api/file/图片#part\\)\\&copy;>\n";
        assert_eq!(
            rewrite_bounded(body, &replacements, expected.len()).unwrap(),
            expected
        );
        assert!(rewrite_bounded(body, &replacements, expected.len() - 1).is_err());
        assert!(rewrite_bounded(body, &replacements, expected.chars().count()).is_err());
        assert!(
            links(expected)
                .unwrap()
                .iter()
                .all(|(_, dest)| dest == destination)
        );
    }
    #[test]
    fn portable_markdown_front_matter_utf8_and_metadata() {
        let (v, body) = split_front_matter(
            b"---\nsource_id: original\ntype: 1\ncustom: [one, two]\n---\nhello",
        )
        .unwrap();
        assert_eq!(v["custom"], json!(["one", "two"]));
        assert_eq!(body, "hello");
        assert!(split_front_matter(&[255]).is_err());
        assert!(split_front_matter(b"---\nfoo: &anchor hi\nbar: *anchor\n---\nhi").is_err());
        assert!(split_front_matter(b"---\nfoo: 1\nfoo: 2\n---\nhi").is_err());
    }
    fn rejects_unreadable_generated_metadata(metadata: Value) {
        let note = json!({"content":"body","type":1,"metadata":metadata});
        let output = render(&note, "body");
        if let Ok(bytes) = &output {
            assert!(
                split_front_matter(bytes).is_err(),
                "fixture must exceed a reader bound"
            );
        }
        assert!(
            output.is_err(),
            "generated front matter must reject unsupported metadata before publication"
        );
    }
    #[test]
    fn portable_markdown_generated_body_obeys_application_limit() {
        let note = json!({"content":"short original","type":1});
        assert!(
            render(&note, &"x".repeat(1048577)).is_err(),
            "rewritten generated body must obey the same 1 MiB reader/application bound"
        );
    }
    #[test]
    fn portable_markdown_generated_front_matter_byte_bound() {
        rejects_unreadable_generated_metadata(json!("x".repeat(65 * 1024)));
    }
    #[test]
    fn portable_markdown_generated_front_matter_token_bound() {
        rejects_unreadable_generated_metadata(json!((0..5000).collect::<Vec<_>>()));
    }
    #[test]
    fn portable_markdown_generated_front_matter_depth_bound() {
        let mut nested = json!("leaf");
        for _ in 0..34 {
            nested = json!([nested]);
        }
        rejects_unreadable_generated_metadata(nested);
    }
    #[test]
    fn portable_markdown_generated_front_matter_supported_metadata_roundtrips() {
        let note = json!({"content":"body","type":1,"metadata":"x".repeat(63*1024)});
        let bytes = render(&note, "body").unwrap();
        let (fields, body) = split_front_matter(&bytes).unwrap();
        assert_eq!(fields["metadata"], note["metadata"]);
        assert_eq!(body, "body");
    }
    #[test]
    fn portable_markdown_link_titles_with_brackets_are_not_destinations() {
        let body = "[photo](old.png \"title ](trap.png\")";
        assert_eq!(
            rewrite(
                body,
                &BTreeMap::from([("old.png".into(), "new.png".into())])
            )
            .unwrap(),
            "[photo](new.png \"title ](trap.png\")"
        );
    }
    #[test]
    fn portable_markdown_stable_ids_rewrite_only_ast_destinations() {
        let old = "/api/v2/resources/123/content";
        let target = "/api/v2/resources/456/content";
        let protected = format!("text {old} `{old}`\n```md\n![code]({old})\n```\n");
        let body = format!("{protected}![image]({old})\n[file][r]\n\n[r]: <{old}>\n");
        let result = rewrite(&body, &BTreeMap::from([(old.into(), target.into())])).unwrap();
        assert!(result.starts_with(&protected));
        assert!(result.contains(&format!("![image]({target})")));
        assert!(result.contains(&format!("[r]: <{target}>")));
    }

    #[test]
    fn portable_markdown_ast_links_do_not_touch_text_or_code() {
        let body = "text a%25%23.png `![code](a%25%23.png)`\n![photo](a%25%23.png \"title\")\n[ref][r]\n\n[r]: <a%25%23.png>\n";
        let replacements = BTreeMap::from([("a%25%23.png".into(), "new.png".into())]);
        let result = rewrite(body, &replacements).unwrap();
        assert!(result.contains("text a%25%23.png `![code](a%25%23.png)`"));
        assert!(result.contains("![photo](new.png \"title\")"));
        assert!(result.contains("[r]: <new.png>"));
    }
}
