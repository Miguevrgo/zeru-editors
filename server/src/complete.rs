//! Completion and signature help, read from the uses the parser recorded
//! where the cursor is: after a `.`, after a `::`, or anywhere else.

use std::collections::HashSet;

use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionItemLabelDetails, Documentation,
    InsertTextFormat, MarkupContent, MarkupKind, ParameterInformation, ParameterLabel, Range,
    SignatureHelp, SignatureInformation, TextEdit,
};

use crate::Lines;
use crate::lexer::{KEYWORDS, Kind, PRIMITIVES};
use crate::parser::{Item, ItemKind, LocalKind, UseKind};
use crate::program::{BUILTINS, Def, Program, Ty, element, generic, part, substitute, type_args};

pub fn completion(
    program: &Program,
    file: usize,
    offset: usize,
    snippets: bool,
) -> Vec<CompletionItem> {
    let text = &program.files[file].text;
    let start = text[..offset]
        .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_')
        .len();
    let head = &text[..start];
    if head.ends_with(':') && !head.ends_with("::") {
        return Vec::new();
    }
    if head.ends_with('#') {
        let mut item = entry("#test", CompletionItemKind::KEYWORD, 1);
        item.insert_text = Some("test".to_string());
        item.filter_text = Some("test".to_string());
        return vec![item];
    }
    let line = &head[head.rfind('\n').map_or(0, |at| at + 1)..];
    let types = &program.files[file].module.types;
    let in_type = types.iter().any(|ty| ty.start <= start && start <= ty.end);
    let uses = &program.files[file].module.uses;
    let mut found = if let Some(found) = import_names(program, file, line) {
        found
    } else if head.ends_with("::") {
        let qualifier = uses.iter().find_map(|used| match used.kind {
            UseKind::Path { qualifier, sep } if sep == start => Some(qualifier),
            _ => None,
        });
        qualifier
            .and_then(|at| program.resolve(file, at))
            .map(|def| path_items(program, file, def))
            .unwrap_or_default()
    } else if head.ends_with('.') && !head.ends_with("..") {
        let object = uses.iter().find_map(|used| match &used.kind {
            UseKind::Member { object, dot } if *dot == start => Some(object),
            _ => None,
        });
        match object.and_then(|object| program.number_type(file, object, 0)) {
            Some(number) => ["MAX", "MIN"]
                .map(|name| CompletionItem {
                    detail: Some(number.to_string()),
                    ..entry(name, CompletionItemKind::CONSTANT, 1)
                })
                .into(),
            None => object
                .and_then(|object| {
                    let ty = program.type_of(file, object)?;
                    let constant = object.ops.is_empty()
                        && object.at.is_some_and(|at| match program.resolve(file, at) {
                            Some(Def::Local(f, i)) => {
                                program.files[f].module.locals[i].decl.starts_with("const ")
                            }
                            Some(Def::Item(f, i)) => {
                                program.files[f].module.items[i].kind == ItemKind::Const
                            }
                            _ => false,
                        });
                    Some(members(program, file, ty, start, constant))
                })
                .unwrap_or_default(),
        }
    } else if in_type {
        let mut found = names(program, file, offset);
        found.retain(|item| match item.kind {
            Some(CompletionItemKind::KEYWORD) => PRIMITIVES.contains(&item.label.as_str()),
            kind => kind.is_some_and(|kind| {
                [
                    CompletionItemKind::STRUCT,
                    CompletionItemKind::ENUM,
                    CompletionItemKind::TYPE_PARAMETER,
                    CompletionItemKind::MODULE,
                ]
                .contains(&kind)
            }),
        });
        found
    } else {
        names(program, file, offset)
    };
    let expected = if in_type {
        None
    } else {
        expected_type(program, file, start)
    };
    for item in &mut found {
        if let Some(expected) = &expected {
            let ty = item
                .label_details
                .as_ref()
                .and_then(|d| d.description.as_ref());
            if let Some(sort) = &mut item.sort_text {
                sort.insert(0, if ty == Some(expected) { '0' } else { '1' });
            }
        }
        let generic = item.kind == Some(CompletionItemKind::STRUCT);
        if generic && !in_type {
            item.insert_text = None;
            item.insert_text_format = None;
        }
        if !snippets && item.insert_text_format.take().is_some() {
            let open = if generic { "<" } else { "(" };
            item.insert_text = Some(format!("{}{open}", item.label));
        }
    }
    found
}

/// What an `import` line names next: the modules under its path after a
/// `.`, or the module's public items after `::`.
fn import_names(program: &Program, file: usize, line: &str) -> Option<Vec<CompletionItem>> {
    let path = line.trim_start().strip_prefix("import ")?;
    let (path, symbols) = match path.split_once("::") {
        Some((path, _)) => (path.trim(), true),
        None => (path.trim_end_matches(|c: char| c != '.'), false),
    };
    let parts: Vec<&str> = path.split('.').filter(|part| !part.is_empty()).collect();
    let std = program
        .prelude
        .and_then(|at| program.files[at].path.parent());
    let dir = match parts.split_first() {
        Some((&"std", rest)) => std?.join(rest.join("/")),
        _ => program.files[file].path.parent()?.join(parts.join("/")),
    };
    if symbols {
        let target = program.find(&dir.with_extension("zr"))?;
        return Some(items_of(program, target, None, 1, |item| item.is_pub));
    }
    let mut found: Vec<CompletionItem> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let module = path.is_dir() || path.extension().is_some_and(|ext| ext == "zr");
            let name = path.file_stem()?.to_str()?.to_string();
            (module && name != "builtin" && path != program.files[file].path).then_some(name)
        })
        .map(|name| entry(&name, CompletionItemKind::MODULE, 1))
        .collect();
    if parts.is_empty() {
        found.push(entry("std", CompletionItemKind::MODULE, 0));
    }
    Some(found)
}

/// An item labelled `label`, sorted in `group`: locals first, then members,
/// the file's items, imports, the prelude and the keywords; constants after
/// the rest of their group.
fn entry(label: &str, kind: CompletionItemKind, group: u8) -> CompletionItem {
    let rank = u8::from(kind == CompletionItemKind::CONSTANT);
    CompletionItem {
        label: label.to_string(),
        kind: Some(kind),
        sort_text: Some(format!("{group}{rank}{label}")),
        ..Default::default()
    }
}

/// The completion of what `def` names: its parameters or type beside the
/// label, its signature and doc comment, and for a function a snippet with a
/// placeholder per parameter.
fn declared(program: &Program, def: Def, group: u8) -> CompletionItem {
    let (label, kind, params, ty) = match def {
        Def::Item(f, at) => {
            let item = &program.files[f].module.items[at];
            let kind = match item.kind {
                ItemKind::Fn => CompletionItemKind::FUNCTION,
                ItemKind::Method => CompletionItemKind::METHOD,
                ItemKind::Struct => CompletionItemKind::STRUCT,
                ItemKind::Enum => CompletionItemKind::ENUM,
                ItemKind::Trait => CompletionItemKind::INTERFACE,
                ItemKind::Const => CompletionItemKind::CONSTANT,
                ItemKind::Field => CompletionItemKind::FIELD,
                ItemKind::Variant => CompletionItemKind::ENUM_MEMBER,
            };
            let callable = matches!(item.kind, ItemKind::Fn | ItemKind::Method);
            let params = (callable || !item.params.is_empty()).then_some(&item.params);
            (item.name.as_str(), kind, params, item.ty.clone())
        }
        Def::Local(f, at) => {
            let local = &program.files[f].module.locals[at];
            let kind = match local.kind {
                LocalKind::TypeParam => CompletionItemKind::TYPE_PARAMETER,
                _ => CompletionItemKind::VARIABLE,
            };
            let ty = match program.local_type(f, at, 0) {
                Some(Ty::Value(_, ty)) => Some(ty),
                _ => None,
            };
            (local.name.as_str(), kind, None, ty)
        }
        Def::Module(f) => {
            let name = program.files[f]
                .path
                .file_stem()
                .and_then(|stem| stem.to_str());
            (
                name.unwrap_or_default(),
                CompletionItemKind::MODULE,
                None,
                None,
            )
        }
    };
    let mut item = entry(label, kind, group);
    item.detail = Some(program.describe(def));
    // Only the doc comment: `detail` already carries the signature.
    if let Def::Item(f, at) = def {
        let docs = &program.files[f].module.items[at].docs;
        item.documentation = (!docs.is_empty()).then(|| {
            Documentation::MarkupContent(MarkupContent {
                kind: MarkupKind::Markdown,
                value: docs.clone(),
            })
        });
    }
    item.label_details = Some(CompletionItemLabelDetails {
        detail: params.map(|params| format!("({})", params.join(", "))),
        description: ty,
    });
    if let Some(params) = params.filter(|_| kind != CompletionItemKind::ENUM_MEMBER) {
        let holes = params.iter().enumerate().map(|(at, param)| {
            let name = param.split(':').next().unwrap_or_default();
            format!("${{{}:{}}}", at + 1, name.trim_start_matches("var ").trim())
        });
        let holes: Vec<String> = holes.collect();
        let end = if holes.is_empty() { "$0" } else { "" };
        item.insert_text = Some(format!("{label}({}){end}", holes.join(", ")));
        item.insert_text_format = Some(InsertTextFormat::SNIPPET);
    }
    if let Def::Item(f, at) = def
        && kind == CompletionItemKind::STRUCT
        && !program.files[f].module.items[at].type_params.is_empty()
    {
        let params = &program.files[f].module.items[at].type_params;
        let holes = params
            .iter()
            .enumerate()
            .map(|(at, name)| format!("${{{}:{name}}}", at + 1));
        item.insert_text = Some(format!("{label}<{}>", holes.collect::<Vec<_>>().join(", ")));
        item.insert_text_format = Some(InsertTextFormat::SNIPPET);
    }
    item
}

/// The items of `file` that `keep` accepts, `owner` being their struct or
/// enum, or none for the file's own items.
fn items_of(
    program: &Program,
    file: usize,
    owner: Option<usize>,
    group: u8,
    keep: impl Fn(&Item) -> bool,
) -> Vec<CompletionItem> {
    let items = program.files[file].module.items.iter().enumerate();
    items
        .filter(|(_, item)| item.owner == owner && keep(item))
        .map(|(at, _)| declared(program, Def::Item(file, at), group))
        .collect()
}

/// The fields and methods of a value, or the functions of a type, that
/// code in `file` may use: every field, as fields are visible wherever their
/// struct is, a method of another module only when public, and never `drop`,
/// which runs by itself; on a type parameter, the methods of the traits that
/// bound it at `offset`.
fn members(
    program: &Program,
    file: usize,
    ty: Ty,
    offset: usize,
    constant: bool,
) -> Vec<CompletionItem> {
    let written = match &ty {
        Ty::Value(_, ty) => ty.as_str(),
        _ => "",
    };
    let (f, owner, on_value, shared) = match ty {
        Ty::Static(f, owner) => (f, owner, false, false),
        Ty::Value(_, ty) if !program.bounds(file, &ty, offset).is_empty() => {
            let traits = program.bounds(file, &ty, offset).into_iter();
            return traits
                .flat_map(|(f, owner)| {
                    items_of(program, f, Some(owner), 1, |m| m.kind == ItemKind::Method)
                })
                .collect();
        }
        Ty::Value(f, ref ty) => match program.struct_of(f, ty) {
            Some((f, owner)) => {
                let written = ty.trim_start_matches(|c: char| c == '(' || c.is_whitespace());
                (
                    f,
                    owner,
                    true,
                    (constant || written.starts_with('&') || written == "str")
                        && !written.starts_with("&var "),
                )
            }
            None => return parts(ty),
        },
    };
    let visible = |member: &Item| member.is_pub || f == file || f == BUILTINS;
    let callable = |member: &Item| {
        visible(member) && member.name != "drop" && !(shared && member.decl.contains("(var self"))
    };
    let name = &program.files[f].module.items[owner].name;
    let elem = element(written);
    let keep = |member: &Item| {
        if !on_value {
            return member.kind == ItemKind::Method && !member.has_self && callable(member);
        }
        if f == BUILTINS
            && let Some(elem) = elem.as_deref()
        {
            match member.name.as_str() {
                "join" if elem != "str" && elem != "T" => return false,
                "sum" | "product" if matches!(elem, "str" | "String" | "bool") => return false,
                _ => {}
            }
        }
        member.kind == ItemKind::Field || member.has_self && callable(member)
    };
    let base = (on_value && f == BUILTINS)
        .then(|| program.sequence_base(owner))
        .flatten();
    let args = type_args(written);
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for parent in std::iter::once(owner).chain(base) {
        let params = &program.files[f].module.items[parent].type_params;
        for at in program.children(f, parent) {
            let member = &program.files[f].module.items[at];
            if !keep(member) || (base.is_some() && !seen.insert(&member.name)) {
                continue;
            }
            let group = if program.files[f].std && member.kind == ItemKind::Field {
                9
            } else {
                1
            };
            let mut item = declared(program, Def::Item(f, at), group);
            if !params.is_empty() && !args.is_empty() {
                let apply = |s: &mut String| *s = substitute(s, params, &args);
                if let Some(signature) = &mut item.detail {
                    apply(signature);
                }
                if let Some(details) = &mut item.label_details {
                    for value in [&mut details.detail, &mut details.description]
                        .into_iter()
                        .flatten()
                    {
                        apply(value);
                    }
                }
            }
            found.push(item);
        }
    }
    if on_value && f != BUILTINS && program.copies(f, owner, 0) {
        found.push(CompletionItem {
            detail: Some(format!("fn copy(self) {name}")),
            ..entry("copy", CompletionItemKind::METHOD, 1)
        });
    }
    found
}

/// The parts of a tuple, as `0` and `1` of `(i32, str)`, each with its type.
fn parts(ty: &str) -> Vec<CompletionItem> {
    let parts = (0..).map_while(|at| Some((at, part(ty, at)?)));
    parts
        .map(|(at, ty)| {
            let mut item = entry(&at.to_string(), CompletionItemKind::FIELD, 1);
            item.detail = Some(ty);
            item
        })
        .collect()
}

/// The variants of an enum, the functions of a struct, or the public items
/// of a module.
fn path_items(program: &Program, file: usize, def: Def) -> Vec<CompletionItem> {
    match def {
        Def::Module(f) => items_of(program, f, None, 1, |item| item.is_pub),
        Def::Item(f, owner) => items_of(program, f, Some(owner), 1, |item| {
            let shown = item.is_pub || item.kind == ItemKind::Variant || f == file || f == BUILTINS;
            !item.has_self && shown
        }),
        Def::Local(..) => Vec::new(),
    }
}

/// The locals in scope at `offset`, the items `file` sees, its imports, the
/// prelude's and the compiler's public items, the keywords and the
/// primitive types.
fn names(program: &Program, file: usize, offset: usize) -> Vec<CompletionItem> {
    let module = &program.files[file].module;
    let mut seen = HashSet::new();
    let locals = program.locals_at(file, offset).into_iter();
    let locals = locals.filter(|&at| seen.insert(&module.locals[at].name));
    let mut found: Vec<CompletionItem> = locals
        .map(|at| declared(program, Def::Local(file, at), 0))
        .collect();
    found.extend(items_of(program, file, None, 2, |_| true));
    let mut seen_modules = HashSet::new();
    for (import, target) in module.imports.iter().zip(&program.files[file].imports) {
        let Some(target) = *target else {
            continue;
        };
        if seen_modules.insert(target) {
            found.push(declared(program, Def::Module(target), 3));
        }
        found.extend(items_of(program, target, None, 3, |item| {
            import.symbols.contains(&item.name)
        }));
    }
    for shared in program.prelude.into_iter().chain([BUILTINS]) {
        if shared != file {
            found.extend(items_of(program, shared, None, 4, |item| item.is_pub));
        }
    }
    let shown: HashSet<String> = found.iter().map(|item| item.label.clone()).collect();
    let importable = importable(program, file).into_iter();
    found.extend(importable.filter(|item| !shown.contains(&item.label)));
    let words = KEYWORDS.iter().chain(&PRIMITIVES);
    found.extend(words.map(|word| entry(word, CompletionItemKind::KEYWORD, 5)));
    found
}

/// The std modules with functions `file` does not import, and the public
/// types and functions it does not import from them, each adding its import
/// when accepted. A module of types alone is used through them, never by name.
fn importable(program: &Program, file: usize) -> Vec<CompletionItem> {
    let Some(std) = program
        .prelude
        .and_then(|at| program.files[at].path.parent())
    else {
        return Vec::new();
    };
    let source = &program.files[file];
    let mut found = Vec::new();
    for (f, module) in program.files.iter().enumerate() {
        let Ok(relative) = module.path.strip_prefix(std) else {
            continue;
        };
        if !module.std || Some(f) == program.prelude || f == file {
            continue;
        }
        let relative = relative.with_extension("");
        let path = format!("std.{}", relative.to_string_lossy().replace('/', "."));
        let imports = source.module.imports.iter().zip(&source.imports);
        let imported: Vec<_> = imports
            .filter(|(_, target)| **target == Some(f))
            .map(|(import, _)| import)
            .collect();
        let items = &module.module.items;
        let functions = items
            .iter()
            .any(|item| item.owner.is_none() && item.is_pub && item.kind == ItemKind::Fn);
        if imported.is_empty() && functions {
            let mut item = declared(program, Def::Module(f), 4);
            item.additional_text_edits = Some(vec![import_edit(&source.text, &path, None)]);
            found.push(item);
        }
        for (at, item) in module.module.items.iter().enumerate() {
            let kinds = [ItemKind::Fn, ItemKind::Struct, ItemKind::Enum];
            let wanted = item.owner.is_none() && item.is_pub && kinds.contains(&item.kind);
            let reachable = item.kind == ItemKind::Fn && !imported.is_empty();
            if !wanted || reachable || imported.iter().any(|i| i.symbols.contains(&item.name)) {
                continue;
            }
            let mut offered = declared(program, Def::Item(f, at), 4);
            let edit = import_edit(&source.text, &path, Some(&item.name));
            offered.additional_text_edits = Some(vec![edit]);
            found.push(offered);
        }
    }
    found
}

/// The edit that makes `text` import `symbol` from the module at `path`, or
/// the module itself: into an `import path::{..}` it has, onto an
/// `import path;`, or as a new import after its last one.
fn import_edit(text: &str, path: &str, symbol: Option<&str>) -> TextEdit {
    let lines = Lines::new(text);
    let insert = |at: usize, new: String| {
        let at = lines.position(at);
        TextEdit::new(Range::new(at, at), new)
    };
    if let Some(symbol) = symbol {
        let braces = format!("import {path}::{{");
        let close = text.find(&braces).and_then(|open| {
            let close = open + text[open..].find('}')?;
            Some((close, text[open + braces.len()..close].trim().is_empty()))
        });
        if let Some((close, empty)) = close {
            return insert(
                close,
                if empty {
                    symbol.into()
                } else {
                    format!(", {symbol}")
                },
            );
        }
        let plain = format!("import {path};");
        if let Some(at) = text.find(&plain) {
            return insert(at + plain.len() - 1, format!("::{{{symbol}}}"));
        }
    }
    let line = match symbol {
        Some(symbol) => format!("import {path}::{{{symbol}}};\n"),
        None => format!("import {path};\n"),
    };
    let mut after = 0;
    for (at, _) in text.match_indices("import ") {
        if text[..at].ends_with('\n') || at == 0 {
            after = text[at..].find('\n').map_or(text.len(), |end| at + end + 1);
        }
    }
    insert(after, line)
}

fn expected_type(program: &Program, file: usize, start: usize) -> Option<String> {
    let source = &program.files[file];
    let module = &source.module;
    let end = module.tokens.partition_point(|t| t.span.end <= start);
    let mut tokens = module.tokens[..end]
        .iter()
        .rev()
        .filter(|t| t.kind != Kind::Comment);
    let last = tokens.next()?.span;
    match program.text(file, last) {
        "=" => {
            let previous = tokens.next()?.span;
            if let Some(local) = module
                .locals
                .iter()
                .rev()
                .find(|l| l.span.end <= previous.start)
                && let Some(crate::parser::Hint::Written(ty)) = &local.hint
                && source.text[local.span.end..last.start]
                    .trim()
                    .strip_prefix(':')
                    .is_some_and(|s| s.trim() == ty)
            {
                return Some(ty.clone());
            }
            let (_, Def::Local(f, at)) = program.at(file, previous.start)? else {
                return None;
            };
            program.shown_local(f, at)
        }
        "return" => module
            .items
            .iter()
            .rev()
            .find(|i| {
                matches!(i.kind, ItemKind::Fn | ItemKind::Method) && i.span.touches(last.start)
            })?
            .ty
            .clone(),
        "(" | "," => {
            let (callee, index) = call_at(program, file, start)?;
            let Def::Item(f, at) = program.resolve(file, callee)? else {
                return None;
            };
            let item = &program.files[f].module.items[at];
            let param = item.params.get(index as usize)?;
            if item.kind == ItemKind::Variant {
                Some(param.clone())
            } else {
                Some(program.specialize(file, callee, f, at, param.split_once(':')?.1.trim()))
            }
        }
        _ => None,
    }
}

fn call_at(program: &Program, file: usize, offset: usize) -> Option<(usize, u32)> {
    let source = &program.files[file];
    let text = &source.text;
    let tokens = &source.module.tokens;
    let end = tokens.partition_point(|t| t.span.end <= offset);
    let mut depth = 0;
    let mut commas = 0;
    for (at, token) in tokens[..end].iter().enumerate().rev() {
        match &text[token.span.start..token.span.end] {
            ")" | "]" | "}" => depth += 1,
            "(" if depth == 0 => {
                let callee = tokens[..at]
                    .iter()
                    .rev()
                    .find(|t| t.kind != Kind::Comment)?
                    .span;
                let used = source.module.uses.iter().position(|u| u.span == callee)?;
                return Some((used, commas));
            }
            "(" | "[" | "{" if depth > 0 => depth -= 1,
            "[" | "{" | ";" if depth == 0 => return None,
            "," if depth == 0 => commas += 1,
            _ => {}
        }
    }
    None
}

pub fn signature_help(program: &Program, file: usize, offset: usize) -> Option<SignatureHelp> {
    let (used, commas) = call_at(program, file, offset)?;
    let def = program.resolve(file, used)?;
    let (label, params, docs) = match def {
        Def::Item(f, at) => {
            let items = &program.files[f].module.items;
            let function = &items[at];
            let label = match (function.kind, function.owner) {
                (ItemKind::Fn | ItemKind::Method, _) => function.decl.clone(),
                (ItemKind::Variant, Some(owner)) => {
                    format!("{}::{}", items[owner].name, function.decl)
                }
                _ => return None,
            };
            let specialize = |text: &str| program.specialize(file, used, f, at, text);
            (
                specialize(&label),
                function.params.iter().map(|p| specialize(p)).collect(),
                function.docs.clone(),
            )
        }
        Def::Local(f, at) => closure_signature(program, f, at)?,
        Def::Module(_) => return None,
    };
    let parameters = params.into_iter().map(|param| ParameterInformation {
        label: ParameterLabel::Simple(param),
        documentation: None,
    });
    let docs = (!docs.is_empty()).then_some(Documentation::MarkupContent(MarkupContent {
        kind: MarkupKind::Markdown,
        value: docs,
    }));
    let mut signatures = vec![SignatureInformation {
        label,
        documentation: docs,
        parameters: Some(parameters.collect()),
        active_parameter: None,
    }];
    if let Def::Item(BUILTINS, i) = def
        && program.files[BUILTINS].module.items[i].name == "split"
    {
        signatures.push(SignatureInformation {
            label: "fn split(self) Vec<str>".to_owned(),
            parameters: Some(Vec::new()),
            ..signatures[0].clone()
        });
    }
    Some(SignatureHelp {
        signatures,
        active_signature: Some(0),
        active_parameter: Some(commas),
    })
}

/// The signature of the closure local `at` of `file` holds: its written
/// `fn(..)` type, or else the `fn(..)` it is given, and each parameter.
fn closure_signature(
    program: &Program,
    file: usize,
    at: usize,
) -> Option<(String, Vec<String>, String)> {
    let local = &program.files[file].module.locals[at];
    let text = &program.files[file].text;
    let written = match &local.hint {
        Some(crate::parser::Hint::Written(ty)) => ty.trim().to_string(),
        _ => {
            let after = &text[local.span.end..];
            let start = after.find("fn(").filter(|&at| after[..at].trim() == "=")?;
            after[start..].lines().next()?.to_string()
        }
    };
    let inner = written.strip_prefix("fn(")?;
    let mut depth = 1;
    let close = inner.char_indices().find_map(|(at, c)| {
        match c {
            '(' | '<' | '[' => depth += 1,
            ')' | '>' | ']' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(at)
    })?;
    let listed = format!("_<{}>", &inner[..close]);
    let params: Vec<String> = generic(&listed)
        .1
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| p.to_string())
        .collect();
    Some((
        format!("{}: fn({})", local.name, params.join(", ")),
        params,
        String::new(),
    ))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;

    const SOURCE: &str = "import std.collections.hashmap::{HashMap};
fn main() {
    var m: HashMap<i64, str> = HashMap.new();
    m.get(&1);
    var v: Vec<i32> = Vec.new();
    v.push(1);
    println(\"{}\", v.len());
    var a: Array<i32, 2> = [2, 1];
    a.sort();
    \"ab\".any(fn(c) c == 97);
    exit(0);
}
";

    /// The program of `source` as `/p/main.zr` with the installed std, and its file.
    fn load(source: &str) -> (Program, usize) {
        let std = crate::check::find_std(crate::check::find_zeru(None).as_deref());
        let root = PathBuf::from("/p/main.zr");
        let read = |path: &Path| match path == root {
            true => Some(source.to_string()),
            false => std::fs::read_to_string(path).ok(),
        };
        let program = Program::load(std::slice::from_ref(&root), std.as_deref(), read);
        let main = program.find(&root).unwrap();
        (program, main)
    }

    /// The completions of `source` right after the first `needle`.
    fn complete(source: &str, needle: &str) -> Vec<CompletionItem> {
        let (program, main) = load(source);
        let offset = source.find(needle).unwrap() + needle.len();
        completion(&program, main, offset, true)
    }

    #[test]
    fn receiver_guides_completion_and_signatures() {
        let source = "fn f(a: str, z: u64) { var v: Vec<u64> = Vec.new(); v.push(z); }";
        let (p, f) = load(source);
        let at = source.find("push(").unwrap() + 5;
        let help = signature_help(&p, f, at).unwrap();
        assert!(help.signatures[0].label.contains("value: u64"));
        assert_eq!(expected_type(&p, f, at).as_deref(), Some("u64"));
        let source = "fn f(v: Vec<u8>) { v.split(); }";
        let (p, f) = load(source);
        let help = signature_help(&p, f, source.find("split(").unwrap() + 6).unwrap();
        assert_eq!(help.signatures.len(), 2);
        let items = complete(source, "v.");
        let detail = |name| {
            items
                .iter()
                .find(|i| i.label == name)
                .unwrap()
                .detail
                .as_deref()
                .unwrap()
        };
        assert!(detail("parse").contains("parse<T>"));
        assert!(detail("contains").contains("t: str"));
        assert!(detail("binary_search").contains("value: u8"));
        for (binding, yes, no) in [
            ("const v = [1,2]", "binary_search", "sort"),
            ("var v: Vec<u8> = Vec.new()", "trim", "join"),
            ("var v = Vec[1]", "product", "join"),
            ("var v: Vec<str> = Vec.new()", "join", "sum"),
            ("const v = \"a\"", "product", "push"),
            ("var v = String.new()", "sort_by", "join"),
        ] {
            let items = complete(&format!("fn main() {{ {binding}; v. }}"), "v.");
            assert!(items.iter().any(|i| i.label == yes), "{binding} {yes}");
            assert!(items.iter().all(|i| i.label != no), "{binding} {no}");
        }
    }

    #[test]
    fn rename_preserves_bindings() {
        let source = "fn f() { const first = 2; const second = 3; println(first, second); }";
        let (p, f) = load(source);
        let (_, first) = p.at(f, source.find("first").unwrap()).unwrap();
        for name in ["second", "fn", "total-count", "_", " first", "i32"] {
            assert!(p.rename(first, name).is_none());
        }
        assert_eq!(p.rename(first, "value").unwrap().len(), 2);
        let (p, f) = load("fn f(x: i32) { if true { const y = 2; println(y); } println(x); }");
        assert!(p.rename(Def::Local(f, 0), "y").is_some());
    }

    #[test]
    fn annotation_removal_keeps_context_dependent_types() {
        for (decl, count) in [
            ("bool = true", 1),
            ("str = \"ok\"", 1),
            ("u64 = 10", 0),
            ("bool = true && false", 0),
        ] {
            let source = format!("fn main() {{ const value: {decl}; }}");
            let (p, f) = load(&source);
            let pos = Lines::new(&source).position(source.find("value").unwrap());
            assert_eq!(
                crate::actions::refactors(&p, f, Range::new(pos, pos)).len(),
                count
            );
        }
    }

    #[test]
    fn expected_types_rank_compatible_names_first() {
        for context in ["const result: str = ", "return ", "show(1, ", "answer = "] {
            let source = format!(
                "fn show(n: i32, text: str) {{}} fn pick(a: i32, z: str) str {{ var answer: str = z; {context}z"
            );
            let (p, f) = load(&source);
            let found = completion(&p, f, source.len(), true);
            let rank = |label: &str| {
                found
                    .iter()
                    .find(|i| i.label == label)
                    .unwrap()
                    .sort_text
                    .as_deref()
                    .unwrap()
            };
            assert!(rank("z") < rank("a"), "{context}");
        }
    }

    #[test]
    fn docs_signatures_and_snippets() {
        let (program, main) = load(SOURCE);
        let at = |needle: &str| SOURCE.find(needle).unwrap() + needle.len();
        let hover = |needle| {
            let (_, defs) = program.meanings(main, at(needle)).unwrap();
            program.markdown(defs[0])
        };
        let get = hover("m.get");
        assert!(get.starts_with(
            "```zeru\nHashMap\npub fn get(self, key: &K) (&V)?\n```\n\n---\n\nReturns a reference"
        ));
        assert!(get.ends_with("println(\"{}\", names.get(&2).is_none()); // true\n```"));
        assert!(hover("v.push").contains("Adds `value` at the end"));
        assert!(hover("println").contains("then a line break"));
        assert!(hover("exit").contains("End the process"));
        assert!(hover("a.sort").contains("Sorts the elements"));
        assert!(hover("\"ab\".any").contains("accepts some byte"));

        let found = completion(&program, main, at("v."), true);
        let push = found.iter().find(|item| item.label == "push").unwrap();
        assert_eq!(push.kind, Some(CompletionItemKind::METHOD));
        assert_eq!(
            push.detail.as_deref(),
            Some("fn push(var self, value: i32)")
        );
        let details = push.label_details.as_ref().unwrap();
        assert_eq!(details.detail.as_deref(), Some("(value: i32)"));
        assert_eq!(push.insert_text.as_deref(), Some("push(${1:value})"));
        assert_eq!(push.insert_text_format, Some(InsertTextFormat::SNIPPET));
        let Some(Documentation::MarkupContent(docs)) = &push.documentation else {
            panic!("push has no documentation");
        };
        assert!(docs.value.starts_with("Adds `value` at the end"));
        let len = found.iter().find(|item| item.label == "len").unwrap();
        assert_eq!(len.insert_text.as_deref(), Some("len()$0"));
        let description = len
            .label_details
            .as_ref()
            .and_then(|d| d.description.as_deref());
        assert_eq!(description, Some("usize"));

        let plain = completion(&program, main, at("v."), false);
        let push = plain.iter().find(|item| item.label == "push").unwrap();
        assert_eq!(push.insert_text.as_deref(), Some("push("));
        assert_eq!(push.insert_text_format, None);

        let names = completion(&program, main, at("println(\"{}\", ") - 1, true);
        let sorted = |label: &str| {
            let item = names.iter().find(|item| item.label == label).unwrap();
            item.sort_text.clone().unwrap()
        };
        assert!(sorted("v") < sorted("main") && sorted("main") < sorted("exit"));
        assert!(sorted("exit") < sorted("while"));
    }

    #[test]
    fn imports_and_functions_before_constants() {
        let labels = |source: &str, needle: &str| {
            let mut found = complete(source, needle);
            found.sort_by(|a, b| a.sort_text.cmp(&b.sort_text));
            found.into_iter().map(|item| item.label).collect::<Vec<_>>()
        };
        assert_eq!(labels("fn main() {}\n#te", "#te"), ["#test"]);
        let modules = labels("import std.\n", "std.");
        assert!(modules.contains(&"fs".into()) && modules.contains(&"collections".into()));
        assert!(!modules.contains(&"builtin".into()));
        assert!(labels("import std.collections.\n", "collections.").contains(&"hashmap".into()));
        assert!(labels("import std.fs::{};\n", "{").contains(&"read_file".into()));
        let source = "import std.math;\nfn main() { math::min(1, 2); }\n";
        let members = labels(source, "math::");
        let min = members.iter().position(|label| label == "min").unwrap();
        assert!(min < members.iter().position(|label| label == "PI").unwrap());
    }

    #[test]
    fn types_only_where_types_go_and_imports_on_accept() {
        let edit = |found: &[CompletionItem], label: &str| {
            let item = found.iter().find(|item| item.label == label).unwrap();
            let edit = &item.additional_text_edits.as_ref().unwrap()[0];
            (
                edit.range.start.line,
                edit.range.start.character,
                edit.new_text.clone(),
            )
        };
        let types = complete("import std.fs;\nfn main() {\n    var m: Ha\n}\n", ": Ha");
        let labels: Vec<&str> = types.iter().map(|item| item.label.as_str()).collect();
        assert!(labels.contains(&"Vec") && labels.contains(&"i64"));
        let map = types.iter().find(|item| item.label == "HashMap").unwrap();
        assert_eq!(map.insert_text.as_deref(), Some("HashMap<${1:K}, ${2:V}>"));
        assert!(!labels.contains(&"main") && !labels.contains(&"println"));
        assert_eq!(
            edit(&types, "HashMap"),
            (1, 0, "import std.collections.hashmap::{HashMap};\n".into())
        );
        let values = complete("fn main() {\n    var x = \n}\n", "= ");
        assert!(values.iter().any(|item| item.label == "main"));
        assert_eq!(edit(&values, "math"), (0, 0, "import std.math;\n".into()));
        assert!(!values.iter().any(|item| item.label == "hashmap"));
        let source = "import std.collections.hashmap::{};\nfn main() { var m: Ha }\n";
        assert_eq!(
            edit(&complete(source, ": Ha"), "HashMap"),
            (0, 33, "HashMap".into())
        );
    }

    #[test]
    fn signature_help_for_variants_closures_and_zip() {
        let source = "enum Shape { Circle(f64), Rect(f64, f64) }
fn main() {
    const s = Shape::Rect(1.0, 2.0);
    const f = fn(x: i32, y: i32) x + y;
    const n = f(1, 2);
    for (a, b) in zip(Vec[1], Vec[2]) {}
}
";
        let (program, main) = load(source);
        let label = |needle: &str| {
            let offset = source.find(needle).unwrap() + needle.len();
            let help = signature_help(&program, main, offset).unwrap();
            (help.signatures[0].label.clone(), help.active_parameter)
        };
        assert_eq!(
            label("Shape::Rect(1.0, "),
            ("Shape::Rect(f64, f64)".into(), Some(1))
        );
        assert_eq!(label("f(1, "), ("f: fn(x: i32, y: i32)".into(), Some(1)));
        assert!(label("zip(").0.starts_with("pub fn zip"));
    }

    #[test]
    fn completion_offers_what_the_compiler_accepts() {
        let labels = |source: &str, needle: &str| {
            complete(source, needle)
                .into_iter()
                .map(|item| item.label)
                .collect::<Vec<_>>()
        };
        let source = "import std.term::{Key};
import std.collections.hashmap::{HashMap};
struct Plain { n: i32 }
fn main() {
    const k = Key::;
    var m: HashMap<i32, i32> = HashMap.new();
    m.
    const p = Plain { n: 1 };
    p.
}
";
        assert!(labels(source, "Key::").contains(&"Enter".to_string()));
        let map = labels(source, "    m.");
        assert!(map.contains(&"insert".to_string()) && map.contains(&"copy".to_string()));
        assert!(map.contains(&"groups".to_string()));
        assert!(!labels(source, "    p.").contains(&"copy".to_string()));
        let owner = "struct Owner { items: Vec<i32> }\nfn main() {\n    const o = Owner { items: Vec.new() };\n    o.\n}\n";
        assert!(labels(owner, "    o.").contains(&"copy".to_string()));
        let bounded =
            "trait Named {\n    fn name(self) str;\n}\nfn greet<T: Named>(who: T) {\n    who.\n}\n";
        assert_eq!(labels(bounded, "who."), ["name"]);
        let twice = "import std.collections.hashmap;\nimport std.collections.hashmap::{HashMap};\nfn main() { var m: ha }\n";
        let found = labels(twice, ": ha");
        assert_eq!(found.iter().filter(|label| *label == "hashmap").count(), 1);
    }

    #[test]
    fn what_a_value_has_after_a_dot() {
        let source = "fn main() {
    const v = \"1\\n2\".lines().map(fn(line) line.);
    const m = i32.;
    var slopes: Array<(usize, u8), 2> = [(1, 1), (3, 1)];
    var a = slopes[0].
}
";
        let labels = |needle| complete(source, needle).into_iter().map(|item| item.label);
        assert!(labels("line) line.").any(|label| label == "parse"));
        assert!(labels("i32.").eq(["MAX", "MIN"]));
        let parts: Vec<_> = complete(source, "[0].")
            .into_iter()
            .map(|item| (item.label, item.detail))
            .collect();
        assert_eq!(
            parts,
            [
                ("0".into(), Some("usize".into())),
                ("1".into(), Some("u8".into()))
            ]
        );
    }
}
