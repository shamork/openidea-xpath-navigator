use super::*;
use openidea_plugin::mock::MockHost;

fn last(h: &MockHost) -> Value {
    serde_json::from_str(&h.view_messages().last().unwrap().1).unwrap()
}
#[test]
fn prefix_path_history_highlights_and_utf16_navigation() {
    let h = MockHost::install();
    h.open_editor(
        "/project/demo.xml",
        "xml",
        "<r>中😀<a/><a/></r>",
        &[(0, 11, 0, 11)],
    );
    let ctx = h.invocation();
    let mut x = XPath::default();
    x.run_command("copy-xpath", &ctx, None).unwrap();
    assert_eq!(h.clipboard().unwrap(), "/r[1]/a[2]");
    for (command, mode) in [
        ("xpath-actions", "prefix"),
        ("show-xpath", "path"),
        ("evaluate-xpath", "evaluate"),
        ("find-xpath", "find"),
    ] {
        x.run_command(command, &ctx, None).unwrap();
        assert_eq!(last(&h)["mode"], mode);
        assert_eq!(last(&h)["nodePath"], "/r[1]/a[2]");
    }
    x.message(&ctx, &json!({"op":"check","query":"//["}))
        .unwrap();
    assert!(!last(&h)["error"].as_str().unwrap().is_empty());
    let run = json!({"op":"run","query":"//a","mode":"evaluate","highlight":true});
    x.message(&ctx, &run).unwrap();
    assert_eq!(h.decorations().values().next().unwrap().len(), 2);
    assert_eq!(
        ctx.editor().unwrap().selections().unwrap()[0]
            .start
            .character,
        6
    );
    x.message(&ctx, &json!({"op":"jump","index":1})).unwrap();
    assert_eq!(
        ctx.editor().unwrap().selections().unwrap()[0]
            .start
            .character,
        10
    );
    h.type_in_editor("x");
    assert!(matches!(
        x.message(&ctx, &json!({"op":"jump","index":1})),
        Err(Error::Stale)
    ));
    x.message(&ctx, &json!({"op":"clear"})).unwrap();
    assert!(h.decorations().is_empty());
    h.open_editor("/project/demo.xml", "xml", "<r><a/></r>", &[]);
    for query in ["count(//a)", "//missing", "//a"] {
        x.message(&ctx, &json!({"op":"run","query":query,"highlight":false}))
            .unwrap();
        if query == "count(//a)" {
            assert_eq!(last(&h)["summary"], "结果：1");
        }
        if query == "//missing" {
            assert_eq!(last(&h)["rows"], json!([]));
        }
    }
    assert!(h.decorations().is_empty());
    assert_eq!(history().unwrap(), ["//a", "//missing", "count(//a)"]);
}
#[test]
fn scoped_search_uses_unsaved_documents_and_skips_malformed_xml() {
    let h = MockHost::install();
    h.add_file("src/a.xml", "<old/>");
    h.add_file("src/nested/b.xml", "<r>\n<item/></r>");
    h.add_file("src/bad.xml", "<broken>");
    h.add_file("outside.xml", "<item/>");
    h.open_editor("/project/src/a.xml", "xml", "<item/>", &[]);
    let ctx = h.invocation();
    let mut x = XPath::default();
    let run = json!({"op":"run","mode":"find","directory":"src","query":"//item"});
    x.handle(VIEW, ViewEvent::Message(run.to_string()), &ctx)
        .unwrap();
    let result = last(&h);
    assert_eq!(result["rows"].as_array().unwrap().len(), 2);
    assert_eq!(result["rows"][1]["line"], 2);
    assert!(result["summary"].as_str().unwrap().contains("bad.xml"));
    x.message(&ctx, &json!({"op":"jump","index":1})).unwrap();
    assert_eq!(ctx.editor().unwrap().path(), "/project/src/nested/b.xml");
    assert!(
        x.message(
            &ctx,
            &json!({"op":"run","mode":"find","directory":"../src","query":"//item"})
        )
        .is_err()
    );
}
#[test]
fn project_scan_continuations_are_cancelled_by_new_search() {
    let h = MockHost::install();
    let ctx = h.invocation();
    let mut x = XPath::default();
    for i in 0..31 {
        h.add_file(&format!("{i}.xml"), "<a/>");
    }
    let run = json!({"op":"run","mode":"find","query":"//a"});
    x.message(&ctx, &run).unwrap();
    let token = last(&h)["token"].clone();
    assert!(token.is_number());
    x.message(&ctx, &run).unwrap();
    let token2 = last(&h)["token"].clone();
    x.message(&ctx, &json!({"op":"continue","token":token}))
        .unwrap();
    assert_eq!(last(&h)["op"], "progress");
    x.message(&ctx, &json!({"op":"continue","token":token2}))
        .unwrap();
    assert_eq!(last(&h)["rows"].as_array().unwrap().len(), 31);
}
