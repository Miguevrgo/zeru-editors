use crate::parser::{Hint, ItemKind, LocalKind};
use crate::{Lines, Program, uri_of};
use lsp_types::{CodeAction, CodeActionKind, Range, TextEdit, WorkspaceEdit};
use std::collections::HashMap;

pub fn refactors(program: &Program, file: usize, range: Range) -> Vec<CodeAction> {
    let source = &program.files[file];
    let lines = Lines::new(&source.text);
    let offset = lines.offset(range.start);
    let insert = |title: String, at, new_text| {
        let pos = lines.position(at);
        let edit = TextEdit::new(Range::new(pos, pos), new_text);
        CodeAction {
            title,
            kind: Some(CodeActionKind::REFACTOR_REWRITE),
            edit: Some(WorkspaceEdit::new(HashMap::from([(
                uri_of(&source.path),
                vec![edit],
            )]))),
            ..Default::default()
        }
    };
    for (at, local) in source.module.locals.iter().enumerate() {
        if local.kind == LocalKind::Var
            && local.span.touches(offset)
            && matches!(local.hint, Some(Hint::Value(_)))
            && let Some(ty) = program.shown_local(file, at)
        {
            return vec![insert(
                format!("Add type annotation: {ty}"),
                local.span.end,
                format!(": {ty}"),
            )];
        }
    }
    for (at, item) in source.module.items.iter().enumerate() {
        if item.kind != ItemKind::Struct
            || !item.name_span.touches(offset)
            || !item.type_params.is_empty()
        {
            continue;
        }
        let children = || program.children(file, at).map(|i| &source.module.items[i]);
        if children().any(|i| i.name == "new") {
            continue;
        }
        let fields: Vec<_> = children().filter(|i| i.kind == ItemKind::Field).collect();
        if fields.is_empty() || fields.iter().any(|f| f.ty.is_none()) {
            continue;
        }
        let parameters = fields
            .iter()
            .map(|f| format!("{}: {}", f.name, f.ty.as_ref().unwrap()))
            .collect::<Vec<_>>()
            .join(", ");
        let values = fields
            .iter()
            .map(|f| format!("{0}: {0}", f.name))
            .collect::<Vec<_>>()
            .join(", ");
        let name = &item.name;
        let public = if item.is_pub { "pub " } else { "" };
        let Some(body) = program.text(file, item.span).strip_suffix('}') else {
            continue;
        };
        let last = fields.last().unwrap().span.end;
        let close = item.span.start + body.len();
        let comma = source
            .module
            .tokens
            .iter()
            .find(|t| t.span.start >= last && t.kind != crate::lexer::Kind::Comment);
        let (pos, comma) = match comma.map(|t| program.text(file, t.span)) {
            Some(",") => (close, ""),
            Some("}") => (last, ","),
            _ => continue,
        };
        let method = format!(
            "{comma}\n    {public}fn new({parameters}) {name} {{\n        return {name} {{ {values} }};\n    }}\n"
        );
        return vec![insert(format!("Generate {name}.new"), pos, method)];
    }
    Vec::new()
}
