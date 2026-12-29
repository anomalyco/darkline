//! Streaming W3C Exclusive XML Canonicalization 1.0 (without comments).
use roxmltree::{Attribute, Node, NodeId, NodeType};
use std::cmp::Ordering;

pub const EXC_C14N_URI: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const MAX_DEPTH: usize = 64;

type RenderedNs = Vec<(Option<String>, String)>;

pub fn exc_c14n_write(
    root: Node<'_, '_>,
    skip: Option<NodeId>,
    inclusive_prefixes: &[&str],
    out: &mut dyn FnMut(&[u8]),
) -> Result<(), String> {
    let mut sink = |chunk: &[u8]| -> Result<(), String> {
        out(chunk);
        Ok(())
    };
    write_node(root, skip, inclusive_prefixes, &mut sink)
}

pub fn exc_c14n_bytes(
    root: Node<'_, '_>,
    skip: Option<NodeId>,
    inclusive_prefixes: &[&str],
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    let mut sink = |chunk: &[u8]| -> Result<(), String> {
        let new_len = output.len().saturating_add(chunk.len());
        if new_len > max_bytes {
            return Err("canonical XML exceeds size limit".into());
        }
        output.extend_from_slice(chunk);
        Ok(())
    };
    write_node(root, skip, inclusive_prefixes, &mut sink)?;
    Ok(output)
}

fn write_node<F>(
    node: Node<'_, '_>,
    skip: Option<NodeId>,
    inclusive_prefixes: &[&str],
    out: &mut F,
) -> Result<(), String>
where
    F: FnMut(&[u8]) -> Result<(), String> + ?Sized,
{
    match node.node_type() {
        NodeType::Root => {
            let mut seen_element = false;
            for child in node.children() {
                if Some(child.id()) == skip {
                    continue;
                }
                match child.node_type() {
                    NodeType::Element => {
                        let mut rendered = RenderedNs::new();
                        write_element(child, skip, inclusive_prefixes, 1, &mut rendered, out)?;
                        seen_element = true;
                    }
                    NodeType::PI => {
                        if seen_element {
                            out(b"\n")?;
                        }
                        write_pi(child, out)?;
                        if !seen_element {
                            out(b"\n")?;
                        }
                    }
                    NodeType::Comment | NodeType::Text | NodeType::Root => {}
                }
            }
            Ok(())
        }
        NodeType::Element => {
            let mut rendered = RenderedNs::new();
            write_element(node, skip, inclusive_prefixes, 1, &mut rendered, out)
        }
        NodeType::Text => {
            let text = node.text().unwrap_or("");
            write_escaped(text, false, out)
        }
        NodeType::PI => write_pi(node, out),
        NodeType::Comment => Ok(()),
    }
}

struct OutAttr<'a, 'input> {
    prefix: Option<&'input str>,
    local: &'input str,
    value: &'a str,
    ns: Option<&'a str>,
}

fn write_element<'a, 'input, F>(
    node: Node<'a, 'input>,
    skip: Option<NodeId>,
    inclusive_prefixes: &[&str],
    depth: usize,
    rendered: &mut RenderedNs,
    out: &mut F,
) -> Result<(), String>
where
    F: FnMut(&[u8]) -> Result<(), String> + ?Sized,
{
    if Some(node.id()) == skip {
        return Ok(());
    }
    if depth > MAX_DEPTH {
        return Err("XML nesting exceeds maximum depth".into());
    }

    let element_prefix = literal_element_prefix(node)?;
    let local = node.tag_name().name();
    let mut attrs = Vec::<OutAttr<'a, 'input>>::new();
    for attr in node.attributes() {
        let prefix = literal_attribute_prefix(node, attr)?;
        if attr.namespace().is_some() != prefix.is_some() {
            return Err("attribute namespace mismatch in source XML".into());
        }
        attrs.push(OutAttr {
            prefix,
            local: attr.name(),
            value: attr.value(),
            ns: attr.namespace(),
        });
    }

    let mut need_default = element_prefix.is_none();
    let mut utilized: Vec<&str> = Vec::new();
    if let Some(prefix) = element_prefix {
        utilized.push(prefix);
    }
    for attr in &attrs {
        if let Some(prefix) = attr.prefix {
            utilized.push(prefix);
        }
    }
    for &prefix in inclusive_prefixes {
        if prefix == "#default" {
            need_default = true;
        } else if !prefix.is_empty() {
            utilized.push(prefix);
        }
    }
    utilized.sort_unstable();
    utilized.dedup();

    let mark = rendered.len();
    let mut default_decl = None;
    let mut prefix_decls: Vec<(&str, &str)> = Vec::new();
    if need_default {
        let uri = node.lookup_namespace_uri(None).unwrap_or("");
        let current = rendered_lookup(rendered, None).unwrap_or("");
        if uri != current {
            default_decl = Some(uri);
            rendered.push((None, uri.to_string()));
        }
    }
    for prefix in utilized {
        if prefix.is_empty() || prefix == "xml" {
            continue;
        }
        let Some(uri) = node.lookup_namespace_uri(Some(prefix)) else {
            continue;
        };
        if uri.is_empty() {
            continue;
        }
        if rendered_lookup(rendered, Some(prefix)) == Some(uri) {
            continue;
        }
        prefix_decls.push((prefix, uri));
        rendered.push((Some(prefix.to_string()), uri.to_string()));
    }
    prefix_decls.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    attrs.sort_by(|a, b| match (a.ns, b.ns) {
        (None, None) => a.local.as_bytes().cmp(b.local.as_bytes()),
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(ua), Some(ub)) => ua.as_bytes().cmp(ub.as_bytes()).then_with(|| a.local.as_bytes().cmp(b.local.as_bytes())),
    });

    out(b"<")?;
    write_qname(element_prefix, local, out)?;
    if let Some(uri) = default_decl {
        out(b" xmlns=\"")?;
        write_escaped(uri, true, out)?;
        out(b"\"")?;
    }
    for (prefix, uri) in &prefix_decls {
        out(b" xmlns:")?;
        out(prefix.as_bytes())?;
        out(b"=\"")?;
        write_escaped(uri, true, out)?;
        out(b"\"")?;
    }
    for attr in &attrs {
        out(b" ")?;
        if let Some(prefix) = attr.prefix {
            out(prefix.as_bytes())?;
            out(b":")?;
        }
        out(attr.local.as_bytes())?;
        out(b"=\"")?;
        write_escaped(attr.value, true, out)?;
        out(b"\"")?;
    }
    out(b">")?;

    for child in node.children() {
        if Some(child.id()) == skip {
            continue;
        }
        match child.node_type() {
            NodeType::Element => {
                write_element(child, skip, inclusive_prefixes, depth + 1, rendered, out)?;
            }
            NodeType::Text => {
                let text = child.text().unwrap_or("");
                write_escaped(text, false, out)?;
            }
            NodeType::PI => write_pi(child, out)?,
            NodeType::Comment | NodeType::Root => {}
        }
    }

    out(b"</")?;
    write_qname(element_prefix, local, out)?;
    out(b">")?;
    rendered.truncate(mark);
    Ok(())
}

fn rendered_lookup<'a>(rendered: &'a RenderedNs, key: Option<&str>) -> Option<&'a str> {
    rendered
        .iter()
        .rev()
        .find(|(prefix, _)| prefix.as_deref() == key)
        .map(|(_, uri)| uri.as_str())
}

fn write_qname<F>(prefix: Option<&str>, local: &str, out: &mut F) -> Result<(), String>
where
    F: FnMut(&[u8]) -> Result<(), String> + ?Sized,
{
    if let Some(prefix) = prefix {
        out(prefix.as_bytes())?;
        out(b":")?;
    }
    out(local.as_bytes())?;
    Ok(())
}

fn literal_element_prefix<'a, 'input>(node: Node<'a, 'input>) -> Result<Option<&'input str>, String> {
    let text = node.document().input_text();
    let start = node.range().start;
    if text.as_bytes().get(start) != Some(&b'<') {
        return Err("invalid element range".into());
    }
    let rest = text.get(start + 1..).ok_or("invalid element range")?;
    let end = rest.find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>').unwrap_or(rest.len());
    let qname = &rest[..end];
    let (prefix, local) = match qname.split_once(':') {
        Some((prefix, local)) => (Some(prefix), local),
        None => (None, qname),
    };
    if local != node.tag_name().name() || prefix.is_some_and(|value| value.is_empty()) {
        return Err("element name mismatch in source XML".into());
    }
    Ok(prefix)
}

fn literal_attribute_prefix<'a, 'input>(
    node: Node<'a, 'input>,
    attr: Attribute<'a, 'input>,
) -> Result<Option<&'input str>, String> {
    let text = node.document().input_text();
    let qname = text.get(attr.range_qname()).ok_or("invalid attribute range")?;
    let (prefix, local) = match qname.split_once(':') {
        Some((prefix, local)) => (Some(prefix), local),
        None => (None, qname),
    };
    if local != attr.name() || prefix.is_some_and(|value| value.is_empty()) {
        return Err("attribute name mismatch in source XML".into());
    }
    Ok(prefix)
}

fn write_pi<F>(node: Node<'_, '_>, out: &mut F) -> Result<(), String>
where
    F: FnMut(&[u8]) -> Result<(), String> + ?Sized,
{
    let pi = node.pi().ok_or("invalid processing instruction")?;
    out(b"<?")?;
    out(pi.target.as_bytes())?;
    if let Some(value) = pi.value
        && !value.is_empty()
    {
        out(b" ")?;
        out(value.as_bytes())?;
    }
    out(b"?>")?;
    Ok(())
}

fn write_escaped<F>(text: &str, attribute: bool, out: &mut F) -> Result<(), String>
where
    F: FnMut(&[u8]) -> Result<(), String> + ?Sized,
{
    let bytes = text.as_bytes();
    let mut start = 0usize;
    for (index, &byte) in bytes.iter().enumerate() {
        let replacement: Option<&'static [u8]> = match byte {
            b'&' => Some(b"&amp;"),
            b'<' => Some(b"&lt;"),
            b'>' if !attribute => Some(b"&gt;"),
            b'"' if attribute => Some(b"&quot;"),
            b'\t' if attribute => Some(b"&#x9;"),
            b'\n' if attribute => Some(b"&#xA;"),
            b'\r' => Some(b"&#xD;"),
            _ => None,
        };
        if let Some(replacement) = replacement {
            if index > start {
                out(&bytes[start..index])?;
            }
            out(replacement)?;
            start = index + 1;
        }
    }
    if start < bytes.len() {
        out(&bytes[start..])?;
    }
    Ok(())
}
