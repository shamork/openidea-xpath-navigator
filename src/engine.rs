use openidea_plugin::Error;
use roxmltree::{Document, NS_XML_URI, Node, NodeType};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use sxd_document::{Package, QName, XmlChar, dom};
use sxd_xpath::{Context, Factory, Value, nodeset::Node as XNode};

pub(super) struct Hit {
    pub(super) label: String,
    pub(super) offset: usize,
    pub(super) end: usize,
}

pub(super) enum Answer {
    Nodes(Vec<Hit>),
    Scalar(String),
}

// roxmltree 0.20 merges adjacent text and CDATA but retains only the first token's range.
fn source_range(node: Node) -> Range<usize> {
    let mut range = node.range();
    if node.is_text() {
        range.end = if let Some(next) = node.next_sibling() {
            next.range().start
        } else {
            let parent = node.parent().unwrap();
            let tail = &node.document().input_text()[range.end..parent.range().end];
            range.end + tail.rfind("</").unwrap_or(0)
        };
    }
    range
}

fn name_test(name: &str, namespace: Option<&str>) -> String {
    let Some(uri) = namespace.filter(|s| !s.is_empty()) else {
        return name.into();
    };
    let literal = if !uri.contains('\'') {
        format!("'{uri}'")
    } else if !uri.contains('"') {
        format!("\"{uri}\"")
    } else {
        format!("concat('{}')", uri.replace('\'', "',\"'\",'"))
    };
    format!("*[local-name()='{name}' and namespace-uri()={literal}]")
}

pub(super) fn path_at(doc: &Document, at: usize) -> Result<String, Error> {
    let here = doc
        .descendants()
        .rfind(|n| !n.is_root() && n.range().start <= at && source_range(*n).contains(&at))
        .ok_or("请将光标放在 XML 节点内")?;
    let mut parts = Vec::new();
    if let Some(attr) = here.attributes().find(|a| a.range().contains(&at)) {
        parts.push(format!("/@{}", name_test(attr.name(), attr.namespace())));
    }
    for n in here.ancestors().take_while(|n| !n.is_root()) {
        let tag = n.tag_name();
        let index = n
            .prev_siblings()
            .filter(|s| s.node_type() == n.node_type() && s.tag_name() == tag)
            .count();
        let test = match n.node_type() {
            NodeType::Element => name_test(tag.name(), tag.namespace()),
            NodeType::Text => "text()".into(),
            NodeType::Comment => "comment()".into(),
            NodeType::PI => "processing-instruction()".into(),
            NodeType::Root => unreachable!(),
        };
        parts.push(format!("/{test}[{index}]"));
    }
    parts.reverse();
    Ok(parts.concat())
}

fn default_alias(root: Node) -> String {
    let mut alias = "d".to_owned();
    while root.lookup_namespace_uri(Some(&alias)).is_some() {
        alias.push('_');
    }
    alias
}

fn root_bindings<'a>(doc: &'a Document, alias: &'a str) -> BTreeMap<&'a str, &'a str> {
    doc.root_element()
        .namespaces()
        .filter(|ns| !ns.uri().is_empty())
        .map(|ns| (ns.name().unwrap_or(alias), ns.uri()))
        .collect()
}

fn prefix(name: &str) -> Option<&str> {
    let end = name.find(|c: char| !c.is_ncname_char())?;
    (name.as_bytes()[end] == b':').then_some(&name[..end])
}

pub(super) fn hints(doc: &Document) -> (Vec<String>, String) {
    let alias = default_alias(doc.root_element());
    let bindings = root_bindings(doc, &alias);
    let input = doc.input_text();
    let mut names = HashSet::new();
    for n in doc.descendants().filter(Node::is_element) {
        let tag = n.tag_name();
        let p = tag
            .namespace()
            .filter(|s| !s.is_empty())
            .map(|_| prefix(&input[n.range().start + 1..]).unwrap_or(&alias));
        names.insert(("", p, tag.name()));
        for attr in n.attributes() {
            let p = attr
                .namespace()
                .and_then(|_| prefix(&input[attr.range().start..]));
            names.insert(("@", p, attr.name()));
        }
    }
    let mut tokens: Vec<_> = names
        .into_iter()
        .map(|(sigil, p, name)| match p {
            Some(p) => format!("{sigil}{p}:{name}"),
            None => format!("{sigil}{name}"),
        })
        .collect();
    tokens.sort_unstable();
    let mappings = bindings
        .iter()
        .map(|(p, uri)| format!("{p}={uri}"))
        .collect::<Vec<_>>()
        .join("\n");
    (tokens, mappings)
}

// sxd-xpath 0.4 panics on unbound prefixes. Check QNames outside literals and axis separators.
fn check_prefixes(mut query: &str, bindings: &BTreeMap<&str, &str>) -> Result<(), Error> {
    while let Some(c) = query.chars().next() {
        if c == '\'' || c == '"' {
            query = query[1..].split_once(c).map_or("", |(_, rest)| rest);
        } else if c.is_ncname_start_char() {
            let end = query
                .find(|c: char| !c.is_ncname_char())
                .unwrap_or(query.len());
            let (name, rest) = query.split_at(end);
            if rest.starts_with(':') && !rest.starts_with("::") && !bindings.contains_key(name) {
                return Err(Error::Invalid(format!("未定义命名空间前缀：{name}")));
            }
            query = rest;
        } else {
            query = &query[c.len_utf8()..];
        }
    }
    Ok(())
}

fn context<'d>(doc: &Document, query: &str, namespaces: &str) -> Result<Context<'d>, Error> {
    let alias = default_alias(doc.root_element());
    let mut bindings = root_bindings(doc, &alias);
    bindings.insert("xml", NS_XML_URI);
    for (i, line) in namespaces.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let (p, uri) = line.split_once('=').unwrap_or_default();
        let (p, uri) = (p.trim(), uri.trim());
        let mut chars = p.chars();
        if !chars.next().is_some_and(XmlChar::is_ncname_start_char)
            || !chars.all(XmlChar::is_ncname_char)
            || p == "xmlns"
            || (p == "xml" && uri != NS_XML_URI)
            || uri.is_empty()
            || uri.contains(char::is_whitespace)
        {
            return Err(Error::Invalid(format!(
                "命名空间第 {} 行应为 前缀=URI",
                i + 1
            )));
        }
        bindings.insert(p, uri);
    }
    check_prefixes(query, &bindings)?;
    let mut ctx = Context::new();
    for (prefix, uri) in bindings {
        ctx.set_namespace(prefix, uri);
    }
    Ok(ctx)
}

// Build from the parsed tree: sxd's XML parser splits entities into separate XPath text nodes.
// Keep source order so even a large result needs no sorting or per-hit sibling scans.
fn build_tree<'d>(doc: &Document, tree: dom::Document<'d>) -> Vec<(XNode<'d>, Range<usize>)> {
    let input = doc.input_text();
    let mut locations = Vec::with_capacity(doc.descendants().len());
    locations.push((XNode::Root(tree.root()), 0..input.len()));
    let mut parents: Vec<(usize, dom::Element)> = Vec::new();
    for n in doc.descendants().skip(1) {
        let range = source_range(n);
        while parents.last().is_some_and(|&(end, _)| end <= range.start) {
            parents.pop();
        }
        let parent = parents.last().map(|&(_, element)| element);
        let child: dom::ChildOfRoot = match n.node_type() {
            NodeType::Element => {
                let tag = n.tag_name();
                let ns = tag.namespace().filter(|s| !s.is_empty());
                let el = tree.create_element(QName::with_namespace_uri(ns, tag.name()));
                if ns.is_some() {
                    el.set_preferred_prefix(prefix(&input[range.start + 1..]));
                }
                // roxmltree includes inherited bindings; sxd looks them up through parents.
                let open_end = n.first_child().map_or(range.end, |c| c.range().start);
                if parent.is_none() {
                    el.register_prefix("xml", NS_XML_URI);
                }
                if input[range.start..open_end].contains("xmlns:") {
                    for ns in n.namespaces() {
                        if let Some(p) = ns.name() {
                            el.register_prefix(p, ns.uri());
                        }
                    }
                }
                if n.has_children() {
                    parents.push((range.end, el));
                }
                el.into()
            }
            NodeType::Text => {
                let text = tree.create_text(n.text().unwrap());
                parent.unwrap().append_child(text);
                locations.push((XNode::Text(text), range));
                continue;
            }
            NodeType::Comment => tree.create_comment(n.text().unwrap()).into(),
            NodeType::PI => {
                let pi = n.pi().unwrap();
                tree.create_processing_instruction(pi.target, pi.value)
                    .into()
            }
            NodeType::Root => unreachable!(),
        };
        if let Some(el) = parent {
            el.append_child(child);
        } else {
            tree.root().append_child(child);
        }
        locations.push((child.into(), range));
        if let Some(el) = child.element() {
            for attr in n.attributes() {
                let name = QName::with_namespace_uri(attr.namespace(), attr.name());
                let a = el.set_attribute_value(name, attr.value());
                if attr.namespace().is_some() {
                    a.set_preferred_prefix(prefix(&input[attr.range().start..]));
                }
                locations.push((XNode::Attribute(a), attr.range()));
            }
        }
    }
    locations
}

pub(super) fn evaluate(doc: &Document, query: &str, namespaces: &str) -> Result<Answer, Error> {
    let query = query.trim();
    let expression = Factory::new()
        .build(query)
        .map_err(|e| Error::Invalid(e.to_string()))?
        .ok_or("请输入 XPath 表达式")?;
    let package = Package::new();
    let ctx = context(doc, query, namespaces)?;
    let tree = package.as_document();
    let locations = build_tree(doc, tree);
    let value = expression
        .evaluate(&ctx, tree.root())
        .map_err(|e| Error::Invalid(e.to_string()))?;
    let Value::Nodeset(nodes) = value else {
        return Ok(Answer::Scalar(value.string()));
    };
    let mut hits = Vec::with_capacity(nodes.size());
    let mut namespaces = HashMap::<_, Vec<_>>::new();
    for ns in nodes.iter().filter_map(|n| n.namespace()) {
        namespaces.entry(ns.parent()).or_default().push(ns);
    }
    for (node, range) in locations {
        if hits.len() == nodes.size() {
            break;
        }
        let offset = range.start;
        let end = range.end;
        if nodes.contains(node) {
            let source = &doc.input_text()[range];
            let snippet = match node {
                XNode::Element(_) => source.split_inclusive('>').next().unwrap(),
                XNode::Text(text) => text.text(),
                XNode::Root(_) => "/",
                _ => source,
            };
            let mut label: String = snippet.chars().take(96).collect();
            if label.trim().is_empty() {
                label = "text()".into();
            }
            hits.push(Hit { label, offset, end });
        }
        if !namespaces.is_empty()
            && let XNode::Element(el) = node
        {
            // Namespace nodes may be inherited, so navigate to the owning element.
            for ns in namespaces.remove(&el).into_iter().flatten() {
                let label = format!("xmlns:{}={}", ns.prefix(), ns.uri());
                hits.push(Hit { label, offset, end });
            }
        }
    }
    Ok(Answer::Nodes(hits))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes(doc: &Document, query: &str, namespaces: &str) -> Vec<Hit> {
        let Answer::Nodes(hits) = evaluate(doc, query, namespaces).unwrap() else {
            panic!("expected node set for {query}")
        };
        hits
    }

    #[test]
    fn repeated_namespaces_and_attributes() {
        let xml = "<r xmlns='urn:t'><a/><a x='猫'/></r>";
        let doc = Document::parse(xml).unwrap();
        let at = xml.find("<a x").unwrap();
        let path = path_at(&doc, at + 1).unwrap();
        let hits = nodes(&doc, &path, "");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].offset, at);
        assert_eq!(&xml[hits[0].offset..hits[0].end], "<a x='猫'/>");
        let hits = nodes(&doc, "//d:a/@x", "");
        assert_eq!(hits[0].offset, xml.find("x=").unwrap());
        assert_eq!(&xml[hits[0].offset..hits[0].end], "x='猫'");
        assert!(matches!(evaluate(&doc, "count(//d:a)", ""), Ok(Answer::Scalar(n)) if n == "2"));
        assert!(evaluate(&doc, "//[", "").is_err());
    }

    #[test]
    fn mixed_content_uses_original_byte_ranges_in_document_order() {
        let xml =
            "<!--外--><r a='1' b='2'>猫&amp;狗<![CDATA[!]]><n>内</n>猫<!--注--><?go x?>猫</r>";
        let doc = Document::parse(xml).unwrap();
        let hits = nodes(&doc, "//comment() | /r/@* | /r/node()", "");
        assert_eq!(
            hits.iter()
                .map(|h| &xml[h.offset..h.end])
                .collect::<Vec<_>>(),
            [
                "<!--外-->",
                "a='1'",
                "b='2'",
                "猫&amp;狗<![CDATA[!]]>",
                "<n>内</n>",
                "猫",
                "<!--注-->",
                "<?go x?>",
                "猫"
            ]
        );
        assert!(
            matches!(evaluate(&doc, "count(/r/text())", ""), Ok(Answer::Scalar(n)) if n == "3")
        );
        for hit in hits {
            let path = path_at(&doc, hit.offset).unwrap();
            let found = nodes(&doc, &path, "");
            assert_eq!(found.len(), 1, "{path}");
            assert_eq!(found[0].offset, hit.offset, "{path}");
        }
    }

    #[test]
    fn hints_and_overrides_share_default_and_named_bindings() {
        let xml = "<r xmlns='urn:a' xmlns:p='urn:b'><p:n p:k='1'/><p:n/><n/></r>";
        let doc = Document::parse(xml).unwrap();
        let (tokens, mappings) = hints(&doc);
        assert_eq!(tokens, ["@p:k", "d:n", "d:r", "p:n"]);
        assert_eq!(mappings, "d=urn:a\np=urn:b");
        let hits = nodes(&doc, "//p:n", "\n p = urn:a \r\n");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].label, "<n/>");
        let hits = nodes(&doc, "//d:r/child::q:n/@q:k", "q=urn:b");
        assert_eq!(&xml[hits[0].offset..hits[0].end], "p:k='1'");
        let path = path_at(&doc, xml.find("p:k").unwrap()).unwrap();
        assert_eq!(nodes(&doc, &path, "")[0].offset, hits[0].offset);
    }

    #[test]
    fn a_declared_d_prefix_does_not_hide_the_default_namespace() {
        let doc = Document::parse("<r xmlns='root' xmlns:d='other'><d:a/><a/></r>").unwrap();
        let (tokens, mappings) = hints(&doc);
        assert!(tokens.contains(&"d_:a".to_owned()));
        assert!(tokens.contains(&"d:a".to_owned()));
        assert_eq!(nodes(&doc, "/d_:r/d:a", &mappings).len(), 1);
        assert_eq!(nodes(&doc, "/d_:r/d_:a", "").len(), 1);
    }

    #[test]
    fn unknown_prefix_is_an_error_but_colons_in_strings_and_axes_are_not() {
        let doc = Document::parse("<r xmlns='urn:x?a=b' xml:lang='en' />").unwrap();
        assert!(evaluate(&doc, "//missing:*", "").is_err());
        for bad in ["q", "=uri", "q= ", "a:b=uri", "bad name=uri"] {
            assert!(evaluate(&doc, "//*", bad).is_err(), "{bad}");
        }
        assert_eq!(
            nodes(
                &doc,
                "/child::q:r[namespace-uri()='urn:x?a=b']/@xml:lang",
                "q=urn:x?a=b"
            )
            .len(),
            1
        );
    }
}
