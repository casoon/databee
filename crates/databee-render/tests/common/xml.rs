//! A strict little XML reader for assertions: it fails on anything not well-formed.
#![allow(dead_code)]

use std::collections::BTreeMap;

#[derive(Debug, Default)]
pub struct Node {
    pub name: String,
    pub attrs: BTreeMap<String, String>,
    pub children: Vec<Node>,
    pub text: String,
}

impl Node {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str)
    }

    pub fn has_class(&self, class: &str) -> bool {
        self.attr("class")
            .is_some_and(|c| c.split(' ').any(|x| x == class))
    }

    /// All descendants (not self) in document order.
    pub fn descendants(&self) -> Vec<&Node> {
        let mut out = Vec::new();
        for c in &self.children {
            out.push(c);
            out.extend(c.descendants());
        }
        out
    }

    pub fn by_class(&self, class: &str) -> Vec<&Node> {
        self.descendants()
            .into_iter()
            .filter(|n| n.has_class(class))
            .collect()
    }

    pub fn find_class(&self, class: &str, key: &str, value: &str) -> &Node {
        self.by_class(class)
            .into_iter()
            .find(|n| n.attr(key) == Some(value))
            .unwrap_or_else(|| panic!("no .{class} with {key}={value}"))
    }

    /// Texts of the direct `<text>` children and of nested groups.
    pub fn texts(&self) -> Vec<&str> {
        self.descendants()
            .into_iter()
            .filter(|n| n.name == "text")
            .map(|n| n.text.as_str())
            .collect()
    }
}

fn unescape(s: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail.find(';').ok_or("unterminated entity")?;
        out.push_str(match &tail[1..end] {
            "amp" => "&",
            "lt" => "<",
            "gt" => ">",
            "quot" => "\"",
            "apos" => "'",
            other => return Err(format!("unknown entity &{other};")),
        });
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

pub fn parse(xml: &str) -> Result<Node, String> {
    let mut stack: Vec<Node> = vec![Node::default()];
    let mut rest = xml;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("<!--") {
            rest = &r[r.find("-->").ok_or("unterminated comment")? + 3..];
        } else if let Some(r) = rest.strip_prefix("</") {
            let end = r.find('>').ok_or("unterminated end tag")?;
            let name = r[..end].trim();
            let node = stack.pop().ok_or("stray end tag")?;
            if node.name != name || stack.is_empty() {
                return Err(format!("mismatched </{name}> for <{}>", node.name));
            }
            stack.last_mut().expect("parent").children.push(node);
            rest = &r[end + 1..];
        } else if let Some(r) = rest.strip_prefix('<') {
            let end = r.find('>').ok_or("unterminated tag")?;
            let (body, empty) = match r[..end].strip_suffix('/') {
                Some(b) => (b, true),
                None => (&r[..end], false),
            };
            let name_end = body.find(char::is_whitespace).unwrap_or(body.len());
            let mut node = Node {
                name: body[..name_end].to_owned(),
                ..Node::default()
            };
            if node.name.is_empty() || node.name.contains(['<', '&', '"']) {
                return Err(format!("bad tag name in <{body}>"));
            }
            let mut attrs = body[name_end..].trim();
            while !attrs.is_empty() {
                let eq = attrs
                    .find('=')
                    .ok_or_else(|| format!("attribute without value in <{body}>"))?;
                let key = attrs[..eq].trim().to_owned();
                let after = attrs[eq + 1..].trim_start();
                let q = after
                    .strip_prefix('"')
                    .ok_or("attribute value not quoted")?;
                let close = q.find('"').ok_or("unterminated attribute value")?;
                if q[..close].contains('<') {
                    return Err("`<` in attribute value".into());
                }
                if node
                    .attrs
                    .insert(key.clone(), unescape(&q[..close])?)
                    .is_some()
                {
                    return Err(format!("duplicate attribute {key}"));
                }
                attrs = q[close + 1..].trim_start();
            }
            if empty {
                stack.last_mut().expect("parent").children.push(node);
            } else {
                stack.push(node);
            }
            rest = &r[end + 1..];
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let text = &rest[..end];
            if text.contains('>') {
                return Err("`>` in text".into());
            }
            stack
                .last_mut()
                .expect("parent")
                .text
                .push_str(&unescape(text)?);
            rest = &rest[end..];
        }
    }
    if stack.len() != 1 {
        return Err("unclosed element".into());
    }
    let mut root = stack.pop().expect("root");
    if root.children.len() != 1 {
        return Err("expected exactly one root element".into());
    }
    Ok(root.children.remove(0))
}
