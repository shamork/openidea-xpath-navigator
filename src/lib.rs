mod engine;
mod search;

use engine::{hints, path_at};
use openidea_plugin::{
    Error, Invocation, NotificationLevel, Plugin, host, register_plugin, text,
    views::{View, ViewEvent, Viewport, Views},
};
use roxmltree::Document;
use search::Search;
use serde_json::{Value, json};

const VIEW: &str = "xpath";
fn send(message: Value) -> Result<(), Error> {
    host::post_view_message(VIEW, &message.to_string())
}
fn history() -> Result<Vec<String>, Error> {
    match host::storage::get("history")? {
        Some(raw) => serde_json::from_str(&raw).map_err(|e| Error::Invalid(e.to_string())),
        None => Ok(vec![]),
    }
}
fn remember(query: &str) -> Result<Vec<String>, Error> {
    let mut items = history()?;
    if items.first().is_none_or(|q| q != query) {
        items.retain(|q| q != query);
        items.insert(0, query.to_owned());
        items.truncate(20);
        host::storage::set("history", &json!(items).to_string())?;
    }
    Ok(items)
}
fn syntax(query: &str) -> Result<(), Error> {
    if query.trim().is_empty() {
        return Err("请输入 XPath 表达式".into());
    }
    sxd_xpath::Factory::new()
        .build(query)
        .map_err(|e| Error::Invalid(e.to_string()))?
        .ok_or("请输入 XPath 表达式")?;
    Ok(())
}

#[derive(Default)]
struct XPath {
    request: u32,
    mode: Option<&'static str>,
    token: u32,
    search: Option<Search>,
}
impl XPath {
    fn init(&self, ctx: &Invocation) -> Result<(), Error> {
        let mode = self.mode.unwrap_or("evaluate");
        let mut msg = json!({"op":"init","request":self.request,"mode":mode,"history":history()?,"path":"","nodePath":"","suggestions":[],"namespaces":""});
        if let Some(editor) = ctx.editor() {
            msg["path"] = json!(editor.path());
            let snapshot = editor.document()?;
            if let Ok(doc) = Document::parse(&snapshot.text) {
                let (tokens, ns) = hints(&doc);
                msg["suggestions"] = json!(tokens);
                msg["namespaces"] = json!(ns);
                if let Some(cursor) = editor.selections()?.first()
                    && let Some(at) = text::offset(&snapshot.text, cursor.start)
                    && let Ok(path) = path_at(&doc, at)
                {
                    msg["nodePath"] = json!(path);
                }
            }
        }
        send(msg)
    }
    fn message(&mut self, ctx: &Invocation, m: &Value) -> Result<(), Error> {
        let query = m["query"].as_str().unwrap_or("").trim();
        match m["op"].as_str() {
            Some("ready") => self.init(ctx),
            Some("check") => send(
                json!({"op":"check","query":m["query"],"error":syntax(query).err().map(|e|e.to_string()).unwrap_or_default()}),
            ),
            Some("clear") => {
                self.search = None;
                host::clear_decorations(VIEW)
            }
            Some("run") => {
                syntax(query)?;
                let search = Search::new(ctx, query, m)?;
                self.token = self.token.wrapping_add(1);
                self.search = Some(search);
                host::clear_decorations(VIEW)?;
                self.next(ctx)
            }
            Some("continue")
                if m["token"].as_u64() == Some(self.token as u64) && self.search.is_some() =>
            {
                self.next(ctx)
            }
            Some("continue") => Ok(()),
            Some("jump") => {
                let index = m["index"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or(Error::Stale)?;
                self.search.as_ref().ok_or(Error::Stale)?.jump(ctx, index)
            }
            _ => Err("未知 XPath 面板操作".into()),
        }
    }
    fn next(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let search = self.search.as_mut().ok_or(Error::Stale)?;
        if let Some(progress) = search.step(ctx)? {
            return send(json!({"op":"progress","token":self.token,"summary":progress}));
        }
        let history = remember(&search.query)?;
        send(
            json!({"op":"results","rows":search.rows(),"summary":search.summary(),"history":history}),
        )
    }
}
impl Plugin for XPath {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        _: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let mode = match id {
            "copy-xpath" => {
                let editor = ctx.editor().ok_or("请先打开 XML 文件")?;
                let snapshot = editor.document()?;
                let doc =
                    Document::parse(&snapshot.text).map_err(|e| Error::Invalid(e.to_string()))?;
                let cursor = editor.selections()?.first().ok_or("缺少光标")?.start;
                let path = path_at(
                    &doc,
                    text::offset(&snapshot.text, cursor).ok_or(Error::Stale)?,
                )?;
                host::copy_to_clipboard(&path)?;
                host::notify(NotificationLevel::Info, "XPath 已复制", &path);
                return Ok(None);
            }
            "xpath-actions" => "prefix",
            "evaluate-xpath" => "evaluate",
            "show-xpath" => "path",
            "find-xpath" => "find",
            _ => return Err(Error::NotFound(id.into())),
        };
        self.mode = Some(mode);
        self.request = self.request.wrapping_add(1);
        host::reveal_view(VIEW)?;
        self.init(ctx)?;
        Ok(None)
    }
}
impl Views for XPath {
    fn render(&mut self, _: &str, _: Option<Viewport>, _: &Invocation) -> Result<View, Error> {
        Ok(View::message("XPath"))
    }
    fn handle(&mut self, _: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if let ViewEvent::Message(raw) = event {
            let m: Value = serde_json::from_str(&raw).map_err(|e| Error::Invalid(e.to_string()))?;
            if let Err(e) = self.message(ctx, &m) {
                return send(json!({"op":"error","error":e.to_string()}));
            }
        }
        Ok(())
    }
}
register_plugin!(XPath, views);

#[cfg(test)]
mod tests;
