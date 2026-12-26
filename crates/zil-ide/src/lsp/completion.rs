use super::{Client, Document, cursor, selection};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionList, CompletionParams,
    CompletionTriggerKind as Trigger, TextEdit,
};
use serde_json::json;

fn request(client: &Client, params: CompletionParams) -> Result<(String, usize), String> {
    if let Some(ctx) = params.context {
        match (ctx.trigger_kind, ctx.trigger_character.as_deref()) {
            (Trigger::INVOKED | Trigger::TRIGGER_FOR_INCOMPLETE_COMPLETIONS, None)
            | (Trigger::TRIGGER_CHARACTER, Some(".")) => {}
            _ => return Err("unsupported completion trigger".into()),
        }
    }
    cursor(client, params.text_document_position)
}

// Replacement span, candidates and order come from one compiler snapshot.
fn project(
    doc: &Document,
    offset: usize,
    replace: std::ops::Range<usize>,
    incomplete: bool,
    candidates: impl IntoIterator<Item = (CompletionItemKind, String, String)>,
) -> Option<CompletionList> {
    if !(replace.start..=replace.end).contains(&offset) {
        return None;
    }
    let range = selection(doc, replace)?;
    if range.start.line != range.end.line {
        return None;
    }
    let items = candidates
        .into_iter()
        .map(|(kind, label, detail)| CompletionItem {
            text_edit: Some(TextEdit::new(range, label.clone()).into()),
            label,
            kind: Some(kind),
            detail: Some(detail),
            ..Default::default()
        })
        .collect();
    Some(CompletionList {
        is_incomplete: incomplete,
        items,
    })
}

fn editor(text: &str) -> (Client, lsp_types::Uri) {
    let uri = "file:///C:/work/completion%20%E9%9B%AA.zil"
        .parse()
        .unwrap();
    let mut client = Client::default();
    let path = super::super::file_path(&uri).unwrap();
    client.scheduler.workspace.open(&path, 3, text).unwrap();
    (client, uri)
}

#[test]
fn dot_and_manual_triggers_use_the_active_utf16_cursor() {
    let text = "fn run() {\r\n/*中😀*/ p.";
    let (client, uri) = editor(text);
    let ask = |character: u32, kind: u32, trigger: Option<&str>| {
        request(
            &client,
            serde_json::from_value(json!({
                "textDocument":{"uri":uri}, "position":{"line":1,"character":character},
                "context":{"triggerKind":kind,"triggerCharacter":trigger}
            }))
            .unwrap(),
        )
    };
    for (kind, trigger) in [(1, None), (2, Some(".")), (3, None)] {
        assert_eq!(ask(10, kind, trigger).unwrap().1, text.len());
    }
    assert!(ask(4, 1, None).is_err());
    assert!(ask(10, 2, Some(":")).is_err());
}

#[test]
fn replacement_covers_the_compiler_range_and_preserves_item_kinds() {
    use CompletionItemKind as K;
    let text = "\r\n/*中😀*/ p.va";
    let (client, uri) = editor(text);
    let doc = client
        .scheduler
        .workspace
        .snapshot(&super::super::file_path(&uri).unwrap())
        .unwrap();
    let end = text.len();
    for (kind, name, number) in [
        (K::VARIABLE, "valid", 6),
        (K::FIELD, "value", 5),
        (K::METHOD, "validate", 2),
        (K::FUNCTION, "value_of", 3),
    ] {
        let list = project(
            &doc,
            end - 1,
            end - 2..end,
            true,
            [(kind, name.into(), "detail".into())],
        )
        .unwrap();
        let list = json!(list);
        assert_eq!(list["isIncomplete"], true);
        let item = &list["items"][0];
        assert_eq!(item["kind"], number);
        assert_eq!(item["detail"], "detail");
        assert_eq!(
            item["textEdit"],
            json!({"range":{"start":{"line":1,"character":10},"end":{"line":1,"character":12}},"newText":name})
        );
    }
    assert!(project(&doc, end, 0..end, false, []).is_none());
    assert!(project(&doc, end, end - 2..end - 1, false, []).is_none());
    assert!(project(&doc, end, end..end + 1, false, []).is_none());
    assert!(
        project(&doc, end, end..end, false, [])
            .unwrap()
            .items
            .is_empty()
    );
}
