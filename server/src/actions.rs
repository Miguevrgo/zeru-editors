use crate::parser::{Hint, ItemKind, LocalKind};
use crate::{Lines, Program, uri_of};
use lsp_types::{CodeAction, CodeActionKind, Range, TextEdit, WorkspaceEdit};
use std::collections::HashMap;

pub fn refactors(program: &Program, file: usize, range: Range) -> Vec<CodeAction> {
    let source = &program.files[file];
    let lines = Lines::new(&source.text);
    let offset = lines.offset(range.start);
    let rewrite = |title: String, start, end, new_text| {
        let edit = TextEdit::new(
            Range::new(lines.position(start), lines.position(end)),
            new_text,
        );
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
        if local.kind != LocalKind::Var || !local.span.touches(offset) {
            continue;
        }
        if let Some(Hint::Written(ty)) = &local.hint {
            let start = local.span.end;
            let Some(rest) = source.text.get(start..local.from) else {
                continue;
            };
            let tokens = crate::lexer::lex(rest);
            if let [colon, annotation, eq, value, end] = tokens.as_slice()
                && &rest[colon.span.start..colon.span.end] == ":"
                && &rest[eq.span.start..eq.span.end] == "="
                && &rest[end.span.start..end.span.end] == ";"
                && ((ty == "str" && value.kind == crate::lexer::Kind::Str)
                    || (ty == "bool"
                        && matches!(&rest[value.span.start..value.span.end], "true" | "false")))
            {
                return vec![rewrite(
                    "Remove redundant type annotation".into(),
                    start,
                    start + annotation.span.end,
                    String::new(),
                )];
            }
        }
        if matches!(local.hint, Some(Hint::Value(_)))
            && let Some(ty) = program.shown_local(file, at)
        {
            return vec![rewrite(
                format!("Add type annotation: {ty}"),
                local.span.end,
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
        return vec![rewrite(format!("Generate {name}.new"), pos, pos, method)];
    }
    Vec::new()
}
