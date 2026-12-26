use super::{Document, Query, selection};
use lsp_server::ErrorCode;
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionList, CompletionParams,
    CompletionTriggerKind as Trigger, TextDocumentPositionParams, TextEdit,
};
use zil_base::{FileId, Fingerprint, Span};
use zil_driver::{CancellationToken, SemanticQuerySnapshot, SymbolKind};

// Private adapter. Only a compiler provider can supply candidates or replacement spans.
pub type Provider = fn(
    &SemanticQuerySnapshot,
    FileId,
    usize,
    Trigger,
    &CancellationToken,
) -> Result<Option<Batch>, ErrorCode>;

pub struct Batch {
    pub replace: Span,
    pub incomplete: bool,
    pub items: Vec<Suggestion>,
}

pub struct Suggestion {
    pub kind: SymbolKind,
    pub name: String,
    pub detail: String,
    pub declaration: Span,
}

pub fn params(value: serde_json::Value) -> Option<(Trigger, TextDocumentPositionParams)> {
    let params: CompletionParams = serde_json::from_value(value).ok()?;
    let trigger = match params.context {
        None => Trigger::INVOKED,
        Some(ctx) => match (ctx.trigger_kind, ctx.trigger_character.as_deref()) {
            (Trigger::INVOKED | Trigger::TRIGGER_FOR_INCOMPLETE_COMPLETIONS, None)
            | (Trigger::TRIGGER_CHARACTER, Some(".")) => ctx.trigger_kind,
            _ => return None,
        },
    };
    Some((trigger, params.text_document_position))
}

fn item_kind(kind: SymbolKind) -> CompletionItemKind {
    use CompletionItemKind as K;
    use SymbolKind::*;
    match kind {
        Local | Param => K::VARIABLE,
        Method => K::METHOD,
        Field => K::FIELD,
        Function | ForeignFunction => K::FUNCTION,
        Module | Import => K::MODULE,
        Struct => K::STRUCT,
        Enum => K::ENUM,
        EnumVariant => K::ENUM_MEMBER,
        Const => K::CONSTANT,
        Trait => K::INTERFACE,
        GenericParam => K::TYPE_PARAMETER,
        TypeAlias => K::REFERENCE,
    }
}

#[derive(Debug, PartialEq)]
pub struct Projected {
    pub list: CompletionList,
    // Compare declarations across roots without exposing compiler identities to the client.
    origins: Vec<(String, Fingerprint, usize, usize)>,
}

pub fn project(
    snapshot: &SemanticQuerySnapshot,
    file: FileId,
    doc: &Document,
    q: &Query,
    batch: Batch,
) -> Option<Projected> {
    if file != batch.replace.file {
        return None;
    }
    let mut origins = Vec::new();
    if q.entries
        .as_ref()
        .is_some_and(|e| e.len() > 1 && !e.contains(&q.path))
    {
        for item in &batch.items {
            let span = item.declaration;
            let src = snapshot.source(span.file)?;
            src.text.get(span.start..span.end)?;
            origins.push((
                src.display_path.clone(),
                src.fingerprint,
                span.start,
                span.end,
            ));
        }
    }
    let list = list(
        doc,
        q.offset,
        batch.replace.start..batch.replace.end,
        batch.incomplete,
        batch
            .items
            .into_iter()
            .map(|i| (item_kind(i.kind), i.name, i.detail)),
    )?;
    Some(Projected { list, origins })
}

fn list(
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
        .enumerate()
        .map(|(rank, (kind, label, detail))| CompletionItem {
            text_edit: Some(TextEdit::new(range, label.clone()).into()),
            sort_text: Some(format!("{rank:08}")),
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

#[cfg(test)]
mod tests {
    use super::super::{Client, cursor};
    use super::*;
    use serde_json::json;

    fn editor(text: &str) -> (Client, lsp_types::Uri) {
        let uri = "file:///C:/work/completion%20%E9%9B%AA.zil"
            .parse()
            .unwrap();
        let mut client = Client::default();
        let path = super::super::super::file_path(&uri).unwrap();
        client.scheduler.workspace.open(&path, 3, text).unwrap();
        (client, uri)
    }

    #[test]
    fn dot_and_manual_triggers_use_the_active_utf16_cursor() {
        let text = "fn run() {\r\n/*中😀*/ p.";
        let (client, uri) = editor(text);
        let ask = |character: u32, kind: u32, trigger: Option<&str>| {
            let (_, pos) = params(json!({
                "textDocument":{"uri":uri}, "position":{"line":1,"character":character},
                "context":{"triggerKind":kind,"triggerCharacter":trigger}
            }))
            .ok_or("invalid trigger")?;
            cursor(&client, pos)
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
            .snapshot(&super::super::super::file_path(&uri).unwrap())
            .unwrap();
        let end = text.len();
        for (kind, name, number) in [
            (K::VARIABLE, "valid", 6),
            (K::FIELD, "value", 5),
            (K::METHOD, "validate", 2),
            (K::FUNCTION, "value_of", 3),
        ] {
            let list = list(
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
            assert_eq!(item["sortText"], "00000000");
            assert_eq!(
                item["textEdit"],
                json!({"range":{"start":{"line":1,"character":10},"end":{"line":1,"character":12}},"newText":name})
            );
        }
        assert!(list(&doc, end, 0..end, false, []).is_none());
        assert!(list(&doc, end, end - 2..end - 1, false, []).is_none());
        assert!(list(&doc, end, end..end + 1, false, []).is_none());
        assert!(
            list(&doc, end, end..end, false, [])
                .unwrap()
                .items
                .is_empty()
        );
    }
}
