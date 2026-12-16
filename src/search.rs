use crate::{
    VIEW,
    engine::{Answer, Hit, evaluate},
};
use openidea_plugin::{Decoration, Error, Invocation, Position, Range, host};
use roxmltree::Document;
use serde_json::{Value, json};
use std::hash::{DefaultHasher, Hash, Hasher};

const LIMIT: usize = 10_000;
struct MatchedFile {
    path: String,
    hash: u64,
    hits: Vec<(Range, String)>,
}
pub(super) struct Search {
    pub query: String,
    namespaces: String,
    highlight: bool,
    root: Option<String>,
    pending: std::vec::IntoIter<String>,
    files: Vec<MatchedFile>,
    count: usize,
    skipped: usize,
    first_error: Option<String>,
    scalar: Option<String>,
    limited: bool,
}
fn fingerprint(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}
// Endpoints of nested matches can overlap. Resolve them in one UTF-16 pass.
fn ranges(text: &str, hits: Vec<Hit>) -> Vec<(Range, String)> {
    let mut offsets: Vec<_> = hits.iter().flat_map(|h| [h.offset, h.end]).collect();
    offsets.sort_unstable();
    offsets.dedup();
    let mut prev = 0;
    let mut pos = Position::default();
    let positions: Vec<_> = offsets
        .iter()
        .map(|&at| {
            for c in text[prev..at].chars() {
                if c == '\n' {
                    pos.line += 1;
                    pos.character = 0;
                } else {
                    pos.character += c.len_utf16() as u32;
                }
            }
            prev = at;
            pos
        })
        .collect();
    let at = |i| positions[offsets.binary_search(&i).unwrap()];
    hits.into_iter()
        .map(|h| (Range::new(at(h.offset), at(h.end)), h.label))
        .collect()
}
impl Search {
    pub fn new(ctx: &Invocation, query: &str, m: &Value) -> Result<Self, Error> {
        let find = m["mode"] == "find";
        let (root, paths) = if find {
            let project = ctx.project().ok_or("请先打开项目")?;
            let directory = m["directory"]
                .as_str()
                .unwrap_or("")
                .trim()
                .replace('\\', "/");
            if directory.starts_with('/')
                || directory.split('/').any(|p| p == "..")
                || directory.contains([':', '*', '?', '[', ']', '{', '}'])
            {
                return Err("请输入项目内的相对目录，不使用通配符".into());
            }
            let dir = directory.trim_start_matches("./").trim_end_matches('/');
            let glob = if dir.is_empty() || dir == "." {
                "**/*.xml".to_string()
            } else {
                format!("{dir}/**/*.xml")
            };
            (
                Some(project.root()?),
                project.find_files(&glob, LIMIT as u32)?,
            )
        } else {
            (None, vec![ctx.editor().ok_or("请先打开 XML 文件")?.path()])
        };
        Ok(Self {
            query: query.into(),
            namespaces: m["namespaces"].as_str().unwrap_or("").into(),
            highlight: m["highlight"].as_bool().unwrap_or(true),
            root,
            limited: paths.len() == LIMIT,
            pending: paths.into_iter(),
            files: vec![],
            count: 0,
            skipped: 0,
            first_error: None,
            scalar: None,
        })
    }
    pub fn step(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let project = ctx.project();
        if let Some(root) = &self.root
            && project.as_ref().ok_or(Error::Stale)?.root()? != *root
        {
            return Err(Error::Stale);
        }
        let mut bytes = 0;
        for _ in 0..24 {
            let Some(path) = self.pending.next() else {
                break;
            };
            let source = if self.root.is_some() {
                project.as_ref().ok_or(Error::Stale)?.read_file(&path)
            } else {
                Ok(ctx.editor().ok_or(Error::Stale)?.document()?.text)
            };
            let result = source.and_then(|text| {
                bytes += text.len();
                let doc = Document::parse(&text).map_err(|e| Error::Invalid(e.to_string()))?;
                let answer = evaluate(&doc, &self.query, &self.namespaces)?;
                Ok((text, answer))
            });
            match result {
                Err(e) if self.root.is_some() => {
                    self.skipped += 1;
                    self.first_error
                        .get_or_insert_with(|| format!("{path}：{e}"));
                }
                Err(e) => return Err(e),
                Ok((_, Answer::Scalar(s))) => {
                    if self.root.is_some() {
                        return Err(
                            "跨文件查询需要返回节点集，例如 //book；标量请使用当前文件查询".into(),
                        );
                    }
                    self.scalar = Some(s);
                }
                Ok((text, Answer::Nodes(mut hits))) if !hits.is_empty() => {
                    if hits.len() > LIMIT - self.count {
                        self.limited = true;
                        hits.truncate(LIMIT - self.count);
                    }
                    self.count += hits.len();
                    let hits = ranges(&text, hits);
                    if self.highlight {
                        let marks: Vec<_> = hits
                            .iter()
                            .map(|(range, _)| Decoration {
                                range: *range,
                                style: "highlight".into(),
                                hover: None,
                                after: None,
                            })
                            .collect();
                        host::set_decorations(&path, VIEW, &marks)?;
                    }
                    self.files.push(MatchedFile {
                        path,
                        hash: fingerprint(&text),
                        hits,
                    });
                    if self.count == LIMIT && self.pending.len() > 0 {
                        self.limited = true;
                        break;
                    }
                }
                _ => {}
            }
            if bytes >= 512 * 1024 {
                break;
            }
        }
        if self.pending.len() > 0 && self.count < LIMIT {
            return Ok(Some(format!(
                "已匹配 {} 个节点，剩余 {} 个文件",
                self.count,
                self.pending.len()
            )));
        }
        if self.root.is_none() && self.count > 0 {
            self.jump(ctx, 0)?;
        }
        Ok(None)
    }
    pub fn rows(&self) -> Vec<Value> {
        self.files.iter().flat_map(|file|{
            let path=self.root.as_deref().and_then(|r|file.path.strip_prefix(r)).unwrap_or(&file.path).trim_start_matches(['/', '\\']);
            file.hits.iter().map(move |(range,label)|json!({"line":range.start.line+1,"label":label,"path":path}))
        }).collect()
    }
    pub fn summary(&self) -> String {
        if let Some(s) = &self.scalar {
            return format!("结果：{s}");
        }
        let mut s = format!("{} 个节点 · {} 个文件", self.count, self.files.len());
        if self.limited {
            s.push_str(" · 达到 10000 个文件或节点上限，请缩小范围");
        }
        if let Some(e) = &self.first_error {
            s.push_str(&format!(" · 跳过 {} 个文件，首个错误：{e}", self.skipped));
        }
        s
    }
    pub fn jump(&self, ctx: &Invocation, mut index: usize) -> Result<(), Error> {
        for file in &self.files {
            if index >= file.hits.len() {
                index -= file.hits.len();
                continue;
            }
            let range = file.hits[index].0;
            if let Some(editor) = ctx.editor().filter(|e| e.path() == file.path) {
                if fingerprint(&editor.document()?.text) != file.hash {
                    return Err(Error::Stale);
                }
                editor.set_selections(&[Range::new(range.start, range.start)])?;
                return editor.reveal(range);
            }
            let project = ctx.project().ok_or(Error::Stale)?;
            if fingerprint(&project.read_file(&file.path)?) != file.hash {
                return Err(Error::Stale);
            }
            return host::open_editor(&file.path, Some(range));
        }
        Err(Error::Stale)
    }
}
