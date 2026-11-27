//! zeru-lsp, the Zeru language server: LSP over stdin and stdout. Requests
//! are answered on the main thread from a fresh parse of the open files and
//! what they import. Syntax errors are published as the user types; the
//! compiler's own errors come from `zeru check`, run on open and on save.

mod check;
mod complete;
mod lexer;
mod parser;
mod program;
mod tokens;

use std::collections::{HashMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread;

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument,
    Notification as _, PublishDiagnostics,
};
use lsp_types::request::{
    CodeActionRequest, Completion, DocumentSymbolRequest, Formatting, GotoDefinition, HoverRequest,
    InlayHintRequest, References, Rename, Request as _, SemanticTokensFullRequest,
    SignatureHelpRequest,
};
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionProviderCapability, CompletionList,
    CompletionOptions, CompletionResponse, Diagnostic, DiagnosticRelatedInformation,
    DiagnosticSeverity, DocumentSymbol, DocumentSymbolResponse, GotoDefinitionResponse, Hover,
    HoverContents, HoverProviderCapability, InlayHint, InlayHintKind, InlayHintLabel, Location,
    MarkupContent, MarkupKind, OneOf, Position, PublishDiagnosticsParams, Range, SemanticTokens,
    SemanticTokensFullOptions, SemanticTokensLegend, SemanticTokensOptions, SemanticTokensResult,
    ServerCapabilities, SignatureHelpOptions, SymbolKind, TextDocumentPositionParams,
    TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions,
    TextDocumentSyncSaveOptions, TextEdit, Uri, WorkspaceEdit,
};
use serde_json::{Value, json};

use lexer::Span;
use parser::{Hint, ItemKind, LocalKind};
use program::{BUILTINS, Def, Program, Ty};

/// What the main loop answers: a message from the editor, which closing
/// its end turns into `exit`, or a finished check.
pub enum Event {
    Lsp(Message),
    Checked(check::Report),
}

/// The server's state: the open files, the diagnostics each source found,
/// and the checks under way.
struct Server {
    connection: Connection,
    events: Sender<Event>,
    docs: HashMap<PathBuf, String>,
    zeru: Option<PathBuf>,
    std: Option<PathBuf>,
    live: HashMap<PathBuf, Vec<Diagnostic>>,
    checked: HashMap<PathBuf, Vec<(PathBuf, Diagnostic)>>,
    taken: HashSet<PathBuf>,
    running: HashMap<PathBuf, check::Running>,
    generation: u64,
    snippets: bool,
}

fn main() -> io::Result<()> {
    let (connection, _threads) = Connection::stdio();
    let (id, params) = connection.initialize_start().map_err(io::Error::other)?;
    let zeru = check::find_zeru(params["initializationOptions"]["zeruPath"].as_str());
    let std = check::find_std(zeru.as_deref());
    let completion = &params["capabilities"]["textDocument"]["completion"];
    let snippets = completion["completionItem"]["snippetSupport"] == true;
    let initialized =
        json!({ "capabilities": capabilities(), "serverInfo": { "name": "zeru-lsp" } });
    connection
        .initialize_finish(id, initialized)
        .map_err(io::Error::other)?;

    let (events, received) = mpsc::channel();
    let forward = events.clone();
    let incoming = connection.receiver.clone();
    thread::spawn(move || {
        for message in incoming {
            if forward.send(Event::Lsp(message)).is_err() {
                return;
            }
        }
        let exit = Notification::new("exit".to_string(), ());
        let _ = forward.send(Event::Lsp(Message::Notification(exit)));
    });
    let mut server = Server {
        connection,
        events,
        docs: HashMap::new(),
        zeru,
        std,
        live: HashMap::new(),
        checked: HashMap::new(),
        taken: HashSet::new(),
        running: HashMap::new(),
        generation: 0,
        snippets,
    };
    for event in received {
        match event {
            Event::Lsp(Message::Request(request)) if request.method == "shutdown" => {
                server.send(Message::Response(Response::new_ok(request.id, ())));
            }
            Event::Lsp(Message::Request(request)) => {
                let id = request.id.clone();
                let response = catch_unwind(AssertUnwindSafe(|| server.respond(request)))
                    .unwrap_or_else(|_| {
                        let code = ErrorCode::InternalError as i32;
                        Response::new_err(id, code, "The analysis failed".to_string())
                    });
                server.send(Message::Response(response));
            }
            Event::Lsp(Message::Notification(notification)) if notification.method == "exit" => {
                break;
            }
            Event::Lsp(Message::Notification(notification)) => server.notified(notification),
            Event::Lsp(Message::Response(_)) => {}
            Event::Checked(report) => server.checked(report),
        }
    }
    server.running.values().for_each(check::Running::kill);
    Ok(())
}

fn capabilities() -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::FULL),
                save: Some(TextDocumentSyncSaveOptions::Supported(true)),
                ..Default::default()
            },
        )),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        document_formatting_provider: Some(OneOf::Left(true)),
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![".".into(), ":".into()]),
            ..Default::default()
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".into(), ",".into()]),
            ..Default::default()
        }),
        semantic_tokens_provider: Some(
            SemanticTokensOptions {
                legend: SemanticTokensLegend {
                    token_types: tokens::LEGEND.to_vec(),
                    token_modifiers: Vec::new(),
                },
                full: Some(SemanticTokensFullOptions::Bool(true)),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    }
}

fn answer<R: lsp_types::request::Request>(
    request: Request,
    handle: impl FnOnce(R::Params) -> R::Result,
) -> Response {
    match serde_json::from_value(request.params) {
        Ok(params) => Response::new_ok(request.id, handle(params)),
        Err(error) => Response::new_err(
            request.id,
            ErrorCode::InvalidParams as i32,
            error.to_string(),
        ),
    }
}

impl Server {
    fn send(&self, message: Message) {
        let _ = self.connection.sender.send(message);
    }

    fn respond(&self, request: Request) -> Response {
        match request.method.as_str() {
            HoverRequest::METHOD => {
                answer::<HoverRequest>(request, |p| self.hover(p.text_document_position_params))
            }
            GotoDefinition::METHOD => answer::<GotoDefinition>(request, |p| {
                self.definition(p.text_document_position_params)
            }),
            References::METHOD => answer::<References>(request, |p| {
                self.references(p.text_document_position, p.context.include_declaration)
            }),
            Rename::METHOD => answer::<Rename>(request, |p| {
                self.rename(p.text_document_position, p.new_name)
            }),
            DocumentSymbolRequest::METHOD => {
                answer::<DocumentSymbolRequest>(request, |p| self.symbols(&p.text_document.uri))
            }
            Formatting::METHOD => answer::<Formatting>(request, |p| {
                let (program, file) = self.program(&p.text_document.uri)?;
                let text = &program.files[file].text;
                let formatted = check::format(self.zeru.as_deref()?, text)?;
                let whole = Lines::new(text).range(Span::new(0, text.len()));
                Some(vec![TextEdit::new(whole, formatted)])
            }),
            CodeActionRequest::METHOD => answer::<CodeActionRequest>(request, |p| {
                let fixes = p.context.diagnostics.into_iter().filter_map(fix_of);
                Some(fixes.map(CodeActionOrCommand::CodeAction).collect())
            }),
            InlayHintRequest::METHOD => answer::<InlayHintRequest>(request, |p| {
                let (program, file) = self.program(&p.text_document.uri)?;
                Some(hints(&program, file))
            }),
            Completion::METHOD => answer::<Completion>(request, |p| {
                let (program, file, offset) = self.locate(&p.text_document_position)?;
                let items = complete::completion(&program, file, offset, self.snippets);
                Some(CompletionResponse::List(CompletionList {
                    is_incomplete: items.is_empty(),
                    items,
                }))
            }),
            SignatureHelpRequest::METHOD => answer::<SignatureHelpRequest>(request, |p| {
                let (program, file, offset) = self.locate(&p.text_document_position_params)?;
                complete::signature_help(&program, file, offset)
            }),
            SemanticTokensFullRequest::METHOD => {
                answer::<SemanticTokensFullRequest>(request, |p| {
                    let (program, file) = self.program(&p.text_document.uri)?;
                    let data = tokens::semantic_tokens(&program, file);
                    Some(SemanticTokensResult::Tokens(SemanticTokens {
                        result_id: None,
                        data,
                    }))
                })
            }
            method => Response::new_err(
                request.id,
                ErrorCode::MethodNotFound as i32,
                format!("{method} is not supported"),
            ),
        }
    }

    /// The program made of every open file and what they import, and the
    /// index in it of the open file `uri` names.
    fn program(&self, uri: &Uri) -> Option<(Program, usize)> {
        let path = path_of(uri)?;
        let mut roots: Vec<PathBuf> = self.docs.keys().cloned().collect();
        roots.sort();
        let program = Program::load(&roots, self.std.as_deref(), |file| self.read(file));
        let file = program.find(&path)?;
        Some((program, file))
    }

    fn locate(&self, at: &TextDocumentPositionParams) -> Option<(Program, usize, usize)> {
        let (program, file) = self.program(&at.text_document.uri)?;
        let offset = Lines::new(&program.files[file].text).offset(at.position);
        Some((program, file, offset))
    }

    /// A file's text: the editor's, if it has the file open.
    fn read(&self, path: &Path) -> Option<String> {
        self.docs
            .get(path)
            .cloned()
            .or_else(|| std::fs::read_to_string(path).ok())
    }

    fn hover(&self, at: TextDocumentPositionParams) -> Option<Hover> {
        let (program, file, offset) = self.locate(&at)?;
        let (span, defs) = program.meanings(file, offset)?;
        let range = Lines::new(&program.files[file].text).range(span);
        let shown: Vec<String> = defs.iter().map(|&def| program.markdown(def)).collect();
        Some(Hover {
            contents: HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: shown.join("\n\n---\n\n"),
            }),
            range: Some(range),
        })
    }

    fn definition(&self, at: TextDocumentPositionParams) -> Option<GotoDefinitionResponse> {
        let (program, file, offset) = self.locate(&at)?;
        let (_, defs) = program.meanings(file, offset)?;
        let mut found: Vec<Location> = defs
            .into_iter()
            .map(|def| program.declared(def))
            .filter(|&(file, _)| file != BUILTINS)
            .map(|(file, span)| location(&program, file, span))
            .collect();
        Some(match found.len() {
            1 => GotoDefinitionResponse::Scalar(found.remove(0)),
            _ => GotoDefinitionResponse::Array(found),
        })
    }

    fn references(
        &self,
        at: TextDocumentPositionParams,
        with_declaration: bool,
    ) -> Option<Vec<Location>> {
        let (program, file, offset) = self.locate(&at)?;
        let (_, def) = program.at(file, offset)?;
        let declared = program.declared(def);
        let found = program.occurrences(def).into_iter();
        let found = found.filter(|&at| (with_declaration || at != declared) && at.0 != BUILTINS);
        Some(
            found
                .map(|(file, span)| location(&program, file, span))
                .collect(),
        )
    }

    /// Rename what the name at the cursor refers to, everywhere the program
    /// names it, unless the standard library declares it.
    #[allow(clippy::mutable_key_type)]
    fn rename(&self, at: TextDocumentPositionParams, name: String) -> Option<WorkspaceEdit> {
        let (program, file, offset) = self.locate(&at)?;
        let (_, def) = program.at(file, offset)?;
        if program.files[program.declared(def).0].std || matches!(def, Def::Module(_)) {
            return None;
        }
        let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
        for (file, span) in program.occurrences(def) {
            let found = location(&program, file, span);
            changes
                .entry(found.uri)
                .or_default()
                .push(TextEdit::new(found.range, name.clone()));
        }
        Some(WorkspaceEdit::new(changes))
    }

    fn symbols(&self, uri: &Uri) -> Option<DocumentSymbolResponse> {
        let (program, file) = self.program(uri)?;
        let lines = Lines::new(&program.files[file].text);
        let items = &program.files[file].module.items;
        #[allow(deprecated)]
        let symbol = |at: usize, children: Option<Vec<DocumentSymbol>>| DocumentSymbol {
            name: items[at].name.clone(),
            detail: Some(items[at].decl.clone()),
            kind: match items[at].kind {
                ItemKind::Fn => SymbolKind::FUNCTION,
                ItemKind::Method => SymbolKind::METHOD,
                ItemKind::Struct => SymbolKind::STRUCT,
                ItemKind::Enum => SymbolKind::ENUM,
                ItemKind::Trait => SymbolKind::INTERFACE,
                ItemKind::Const => SymbolKind::CONSTANT,
                ItemKind::Field => SymbolKind::FIELD,
                ItemKind::Variant => SymbolKind::ENUM_MEMBER,
            },
            tags: None,
            deprecated: None,
            range: lines.range(items[at].span),
            selection_range: lines.range(items[at].name_span),
            children,
        };
        let top = (0..items.len()).filter(|&at| items[at].owner.is_none());
        let found = top.map(|at| {
            let children = program.children(file, at).map(|child| symbol(child, None));
            symbol(at, Some(children.collect()))
        });
        Some(DocumentSymbolResponse::Nested(found.collect()))
    }

    fn notified(&mut self, notification: Notification) {
        let params = notification.params;
        match notification.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let Ok(params) =
                    serde_json::from_value::<lsp_types::DidOpenTextDocumentParams>(params)
                else {
                    return;
                };
                let Some(path) = path_of(&params.text_document.uri) else {
                    return;
                };
                self.docs.insert(path.clone(), params.text_document.text);
                self.lint(&path);
                self.check(&path);
            }
            DidChangeTextDocument::METHOD => {
                let Ok(mut params) =
                    serde_json::from_value::<lsp_types::DidChangeTextDocumentParams>(params)
                else {
                    return;
                };
                let (Some(path), Some(change)) = (
                    path_of(&params.text_document.uri),
                    params.content_changes.pop(),
                ) else {
                    return;
                };
                self.docs.insert(path.clone(), change.text);
                self.taken.remove(&path);
                self.lint(&path);
            }
            DidSaveTextDocument::METHOD => {
                let Ok(params) =
                    serde_json::from_value::<lsp_types::DidSaveTextDocumentParams>(params)
                else {
                    return;
                };
                if let Some(path) = path_of(&params.text_document.uri) {
                    self.check(&path);
                }
            }
            DidCloseTextDocument::METHOD => {
                let Ok(params) =
                    serde_json::from_value::<lsp_types::DidCloseTextDocumentParams>(params)
                else {
                    return;
                };
                if let Some(path) = path_of(&params.text_document.uri) {
                    self.docs.remove(&path);
                    self.live.remove(&path);
                    self.taken.remove(&path);
                    self.publish(&path);
                }
            }
            _ => {}
        }
    }

    /// Publish the syntax errors of the open file at `path`.
    fn lint(&mut self, path: &Path) {
        let text = &self.docs[path];
        let lines = Lines::new(text);
        let errors = parser::parse(text).errors;
        let found = errors
            .into_iter()
            .map(|(span, message)| error(lines.range(span), message));
        self.live.insert(path.to_path_buf(), found.collect());
        self.publish(path);
    }

    /// Start checking `path` with the compiler, stopping a check of it that
    /// is still under way.
    fn check(&mut self, path: &Path) {
        let Some(zeru) = &self.zeru else {
            return;
        };
        if let Some(old) = self.running.remove(path) {
            old.kill();
        }
        self.generation += 1;
        let entry = self.entry(path);
        if let Ok(running) = check::spawn(zeru, path, &entry, self.generation, self.events.clone())
        {
            self.running.insert(path.to_path_buf(), running);
        }
    }

    /// The file to compile to check `path`: itself, unless its imports resolve
    /// from a folder above its own. Then a file of that folder that imports
    /// it, as `main.zr` reaches `rivales/oro.zr`.
    fn entry(&self, path: &Path) -> PathBuf {
        let read = |file: &Path| self.read(file);
        let module = parser::parse(&read(path).unwrap_or_default());
        let dir = program::base(path, &module, read);
        if Some(dir.as_path()) == path.parent() {
            return path.to_path_buf();
        }
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|file| file.extension().is_some_and(|ext| ext == "zr"))
            .collect();
        files.sort();
        files
            .into_iter()
            .find(|file| {
                Program::load(std::slice::from_ref(file), None, read)
                    .find(path)
                    .is_some()
            })
            .unwrap_or_else(|| path.to_path_buf())
    }

    /// Take in the errors of the latest check of a file, which then replace
    /// its live syntax errors until it changes again, if the check read what
    /// the editor holds.
    fn checked(&mut self, report: check::Report) {
        let current = self
            .running
            .get(&report.root)
            .map(|running| running.generation);
        if current != Some(report.generation) {
            return;
        }
        self.running.remove(&report.root);
        let dir = report.dir.as_path();
        let found: Vec<(PathBuf, Diagnostic)> = report
            .errors
            .iter()
            .filter_map(|found| {
                let (path, range) = Self::place(dir, found)?;
                let notes = found["notes"].as_array().into_iter().flatten();
                let related = notes.filter_map(|note| {
                    let (path, range) = Self::place(dir, note)?;
                    Some(DiagnosticRelatedInformation {
                        location: Location::new(uri_of(&path), range),
                        message: note["message"].as_str()?.to_string(),
                    })
                });
                let mut message = found["message"].as_str()?.to_string();
                if let Some(help) = found["help"].as_str() {
                    message = format!("{message}\nhelp: {help}");
                }
                let mut diagnostic = error(range, message);
                diagnostic.related_information = Some(related.collect());
                if let Some((path, range)) = Self::place(dir, &found["fix"]) {
                    let edit = TextEdit::new(range, found["fix"]["text"].as_str()?.to_string());
                    let title = found["help"].as_str().unwrap_or("Fix it");
                    diagnostic.data =
                        Some(json!({ "title": title, "uri": uri_of(&path), "edit": edit }));
                }
                if found["severity"] == "warning" {
                    diagnostic.severity = Some(DiagnosticSeverity::WARNING);
                }
                Some((path, diagnostic))
            })
            .collect();
        let old = self
            .checked
            .insert(report.root.clone(), found)
            .unwrap_or_default();
        if std::fs::read_to_string(&report.root).ok().as_ref() == self.docs.get(&report.root) {
            self.taken.insert(report.root.clone());
        }
        let mut touched: Vec<PathBuf> = old.into_iter().map(|(path, _)| path).collect();
        touched.extend(
            self.checked[&report.root]
                .iter()
                .map(|(path, _)| path.clone()),
        );
        touched.push(report.root);
        touched.sort();
        touched.dedup();
        for path in touched {
            self.publish(&path);
        }
    }

    /// Where an error the compiler printed is: its file, relative to `dir`
    /// where it ran, and its range in the text it read, from 1-based lines
    /// and byte columns.
    fn place(dir: &Path, found: &Value) -> Option<(PathBuf, Range)> {
        let path = dir.join(found["file"].as_str()?);
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let lines = Lines::new(&text);
        let at = |line: &str, column: &str| {
            Some(lines.at(found[line].as_u64()?, found[column].as_u64()?))
        };
        let span = Span::new(at("line", "column")?, at("end_line", "end_column")?);
        Some((path, lines.range(span)))
    }

    /// Publish what the compiler last found in `path`, and its live syntax
    /// errors unless a check has replaced them since it last changed.
    fn publish(&self, path: &Path) {
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let checked = self
            .checked
            .values()
            .flatten()
            .filter(|(file, _)| file == path);
        let live = self
            .live
            .get(path)
            .filter(|_| !self.taken.contains(path))
            .into_iter()
            .flatten();
        for diagnostic in checked.map(|(_, diagnostic)| diagnostic).chain(live) {
            if !diagnostics.contains(diagnostic) {
                diagnostics.push(diagnostic.clone());
            }
        }
        let params = PublishDiagnosticsParams {
            uri: uri_of(path),
            diagnostics,
            version: None,
        };
        let notification = Notification::new(PublishDiagnostics::METHOD.to_string(), params);
        self.send(Message::Notification(notification));
    }
}

/// The edit the compiler suggested for `diagnostic`, as a quick fix.
fn fix_of(diagnostic: Diagnostic) -> Option<CodeAction> {
    let data = diagnostic.data.clone()?;
    let uri: Uri = serde_json::from_value(data["uri"].clone()).ok()?;
    let edit: TextEdit = serde_json::from_value(data["edit"].clone()).ok()?;
    Some(CodeAction {
        title: data["title"].as_str()?.to_string(),
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics: Some(vec![diagnostic]),
        edit: Some(WorkspaceEdit::new(HashMap::from([(uri, vec![edit])]))),
        is_preferred: Some(true),
        ..Default::default()
    })
}

fn error(range: Range, message: String) -> Diagnostic {
    Diagnostic {
        range,
        severity: Some(DiagnosticSeverity::ERROR),
        source: Some("zeru".to_string()),
        message,
        ..Default::default()
    }
}

fn location(program: &Program, file: usize, span: Span) -> Location {
    let range = Lines::new(&program.files[file].text).range(span);
    Location::new(uri_of(&program.files[file].path), range)
}

fn path_of(uri: &Uri) -> Option<PathBuf> {
    let path = uri.path().as_estr().decode().into_string().ok()?;
    Some(PathBuf::from(path.into_owned()))
}

fn uri_of(path: &Path) -> Uri {
    let mut uri = String::from("file://");
    for byte in path.to_string_lossy().bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                uri.push(byte as char)
            }
            _ => uri.push_str(&format!("%{byte:02X}")),
        }
    }
    uri.parse().expect("an encoded path is a URI")
}

/// The types the source leaves out, shown after each name as `: T`, and
/// the parameter each argument of a call goes to, shown before it as
/// `name:` unless the argument is a name already saying so.
fn hints(program: &Program, file: usize) -> Vec<InlayHint> {
    let text = &program.files[file].text;
    let lines = Lines::new(text);
    let hint = |at: usize, label: String, kind| InlayHint {
        position: lines.position(at),
        label: InlayHintLabel::String(label),
        kind: Some(kind),
        text_edits: None,
        tooltip: None,
        padding_left: None,
        padding_right: (kind == InlayHintKind::PARAMETER).then_some(true),
        data: None,
    };
    let mut found = Vec::new();
    for (callee, args) in &program.files[file].module.calls {
        let Some(Def::Item(f, at)) = program.resolve(file, *callee) else {
            continue;
        };
        let function = &program.files[f].module.items[at];
        let prints = ["print", "println", "eprint", "eprintln", "format", "assert"];
        if !matches!(function.kind, ItemKind::Fn | ItemKind::Method)
            || f == BUILTINS && prints.contains(&function.name.as_str())
        {
            continue;
        }
        for (param, &arg) in function.params.iter().zip(args) {
            let name = param.split(':').next().unwrap_or_default();
            let name = name.trim().trim_start_matches("var ").trim();
            let written = text[arg..].trim_start_matches(['&', '*']);
            let written = written.trim_start_matches("var ");
            let mut written = written.split(|c: char| !c.is_alphanumeric() && c != '_');
            if written.next() != Some(name) {
                found.push(hint(arg, format!("{name}:"), InlayHintKind::PARAMETER));
            }
        }
    }
    let locals = program.files[file].module.locals.iter().enumerate();
    let types = locals
        .filter(|(_, local)| matches!(local.kind, LocalKind::Var | LocalKind::Binding))
        .filter(|(_, local)| !matches!(local.hint, Some(Hint::Written(_))))
        .filter_map(|(at, local)| {
            let Some(Ty::Value(_, ty)) = program.local_type(file, at, 0) else {
                return None;
            };
            Some(hint(local.span.end, format!(": {ty}"), InlayHintKind::TYPE))
        });
    found.extend(types);
    found
}

/// A file's text and where its lines start, to turn byte offsets into LSP
/// positions, whose columns count UTF-16 units, and back.
pub struct Lines<'t> {
    text: &'t str,
    starts: Vec<usize>,
}

impl<'t> Lines<'t> {
    pub fn new(text: &'t str) -> Self {
        let starts = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(at, _)| at + 1))
            .collect();
        Self { text, starts }
    }

    pub fn position(&self, offset: usize) -> Position {
        let offset = offset.min(self.text.len());
        let line = self.starts.partition_point(|&start| start <= offset) - 1;
        let column = self.text[self.starts[line]..offset].encode_utf16().count();
        Position::new(line as u32, column as u32)
    }

    pub fn offset(&self, position: Position) -> usize {
        let Some(&start) = self.starts.get(position.line as usize) else {
            return self.text.len();
        };
        let mut units = 0;
        for (at, ch) in self.text[start..].char_indices() {
            if units >= position.character as usize || ch == '\n' {
                return start + at;
            }
            units += ch.len_utf16();
        }
        self.text.len()
    }

    /// The offset of a 1-based line and byte column.
    pub fn at(&self, line: u64, column: u64) -> usize {
        let start = self.starts.get((line as usize).saturating_sub(1)).copied();
        let offset = start.unwrap_or(self.text.len()) + (column as usize).saturating_sub(1);
        self.text.floor_char_boundary(offset)
    }

    pub fn range(&self, span: Span) -> Range {
        Range::new(self.position(span.start), self.position(span.end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hint_names_each_argument_unless_it_says_so() {
        let source = "fn area(w: i32, h: i32) i32 { return w * h; }
fn main() {
    var h = 2;
    var w = 3;
    area(3, h);
    area(*&w, h);
}
";
        let labels = labels(source);
        assert_eq!(labels, ["w:", ": i32", ": i32"]);
    }

    #[test]
    fn slice_methods_have_their_type() {
        let source = "fn main() {\n    var v: Vec<i64> = [1];\n    var part = v[..];\n    var total = part.sum();\n}\n";
        let labels = labels(source);
        assert_eq!(labels, [": &[i64]", ": i64"]);
    }

    #[test]
    fn parentheses_around_one_name_only_group_it() {
        let source = "fn pair() (i32, (bool, u8)) { return (1, (true, 2)); }\nfn main() {\n    var (n, ((flag), _)) = pair();\n}\n";
        let labels = labels(source);
        assert_eq!(labels, [": i32", ": bool"]);
    }

    #[test]
    fn an_if_giving_a_value_has_its_type() {
        let source =
            "fn main() {\n    var sign = if 1 < 2 { -1 } else if 2 < 3 { 0 } else { 1 };\n}\n";
        let root = PathBuf::from("/p/main.zr");
        let read = |_: &Path| Some(source.to_string());
        let program = Program::load(std::slice::from_ref(&root), None, read);
        let main = program.find(&root).unwrap();
        assert!(program.files[main].module.errors.is_empty());
        let labels: Vec<String> = hints(&program, main)
            .into_iter()
            .map(|hint| match hint.label {
                InlayHintLabel::String(label) => label,
                _ => String::new(),
            })
            .collect();
        assert_eq!(labels, [": i32"]);
    }

    #[test]
    fn a_range_counts_in_the_type_of_its_bounds() {
        let source = "fn main() {\n    var v: Vec<u8> = Vec.new();\n    var _ = v.len();\n    for i in 0..v.len() {}\n    for j in 0..3 {}\n    for _ in 0..3 {}\n}\n";
        let labels = labels(source);
        assert_eq!(labels, [": usize", ": i32"]);
    }

    #[test]
    fn number_limits_have_their_type() {
        let source = "fn main() {\n    var low = i64.MAX;\n    var high = f32.MIN;\n}\n";
        let labels = labels(source);
        assert_eq!(labels, [": i64", ": f32"]);
    }

    #[test]
    fn tuple_names_take_their_part_type() {
        let source = "fn pair() (i32, (bool, str)) { return (1, (true, \"a\")); }
fn main() {
    var (n, (flag, _)) = pair();
    var xs: Vec<(u8, f64)> = Vec.new();
    for (byte, weight) in xs {}
    var ys: Vec<i64> = Vec.new();
    for (x, y) in zip(xs, ys) {}
}
";
        let labels = labels(source);
        assert_eq!(
            labels,
            [": i32", ": bool", ": u8", ": f64", ": (u8, f64)", ": i64"]
        );
    }

    #[test]
    fn tuple_parts_have_their_type() {
        let source = "fn main() {
    var slopes: Array<(usize, u8), 2> = [(1, 1), (3, 1)];
    var a = slopes[0].1;
    var t: (f64, (bool, u8)) = (1.5, (true, 2));
    var b = t.1.0;
}
";
        let labels = labels(source);
        assert_eq!(labels, [": u8", ": bool"]);
    }

    #[test]
    fn raw_strings_and_exponents_have_their_type() {
        let labels = labels("fn main() {\n    var r = `raw`;\n    var e = 1e5;\n}\n");
        assert_eq!(labels, [": str", ": f64"]);
    }

    /// The inlay hints of the one file `source`, as their labels.
    fn labels(source: &str) -> Vec<String> {
        let root = PathBuf::from("/p/main.zr");
        let read = |_: &Path| Some(source.to_string());
        let program = Program::load(std::slice::from_ref(&root), None, read);
        let main = program.find(&root).unwrap();
        hints(&program, main)
            .into_iter()
            .map(|hint| match hint.label {
                InlayHintLabel::String(label) => label,
                _ => String::new(),
            })
            .collect()
    }
}
