//! The one reader for JSON in model replies: thinking blocks, code fences and chatter around the
//! object are all tolerated.

use serde_json::Value;

/// Removes `<think>`-style blocks, including one left open or one whose opening tag lived in the
/// prompt template.
pub fn strip_think_blocks(raw: &str) -> String {
    let mut out = raw.to_string();
    for (open, close) in [
        ("<think>", "</think>"),
        ("<thought>", "</thought>"),
        ("<|thought|>", "<|/thought|>"),
    ] {
        while let Some(start) = out.find(open) {
            if let Some(end_rel) = out[start + open.len()..].find(close) {
                let end = start + open.len() + end_rel + close.len();
                out.replace_range(start..end, " ");
            } else {
                out.truncate(start);
                break;
            }
        }
        if let Some(end_idx) = out.find(close) {
            out = out[end_idx + close.len()..].to_string();
        }
    }
    out
}

/// The body of a reply that opens with a code fence, else the trimmed reply.
pub fn strip_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let body = rest.find('\n').map_or(rest, |nl| &rest[nl + 1..]);
    body.rfind("```").map_or(body, |end| &body[..end]).trim()
}

/// The first complete JSON object in a reply. A truncated or malformed object is never answered
/// with one nested inside it.
pub fn extract_json_object(reply: &str) -> Option<Value> {
    let object = |text: &str| serde_json::from_str::<Value>(text).ok().filter(Value::is_object);
    // Whole-object replies go first: their strings may legitimately mention a think tag.
    if let Some(found) = object(strip_code_fence(reply)) {
        return Some(found);
    }
    let text = strip_think_blocks(reply);
    let (mut depth, mut start, mut quoted, mut escaped) = (0usize, 0usize, false, false);
    for (at, byte) in text.bytes().enumerate() {
        if quoted {
            quoted = escaped || byte != b'"';
            escaped = !escaped && byte == b'\\';
            continue;
        }
        match byte {
            b'"' => quoted = depth > 0,
            b'{' => {
                if depth == 0 {
                    start = at;
                }
                depth += 1;
            }
            b'}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(found) = object(&text[start..=at]) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_object_out_of_fences_thinking_and_prose() {
        let want = serde_json::json!({ "a": "b } \" {", "n": { "k": 1 } });
        let body = want.to_string();
        for reply in [
            body.clone(),
            format!("```json\n{body}\n```"),
            format!("```json\n{body}"),
            format!("<think>try {{\"a\":0}}</think>\n```json\n{body}\n```"),
            format!("plan {{\"a\":0}}</think>{body}"),
            format!("Use {{x}} here:\n{body}\nThat covers {{y}}."),
        ] {
            assert_eq!(extract_json_object(&reply), Some(want.clone()), "{reply}");
        }
        for reply in ["no json", "[1]", r#"{"cards":[{"front":"a","back":"b"}"#, r#"{"cards":[{"front":"a"},]}"#] {
            assert_eq!(extract_json_object(reply), None, "{reply}");
        }
    }
}
