//! The program: the open files, every module they import, the prelude and
//! the compiler's built-ins, each parsed on its own, and what each name in
//! them refers to. Types are only the ones written in the source.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::lexer::{Kind, PRIMITIVES, Span, lex};
use crate::parser::{Chain, Hint, ItemKind, LocalKind, Module, Op, UseKind, parse};

#[derive(Clone)]
pub struct Source {
    pub text: Rc<str>,
    pub module: Rc<Module>,
}

impl Source {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.into(),
            module: Rc::new(parse(text)),
        }
    }
}

#[derive(Clone)]
pub struct File {
    pub path: PathBuf,
    pub text: Rc<str>,
    pub module: Rc<Module>,
    pub std: bool,
    pub imports: Vec<Option<usize>>,
}

#[derive(Clone)]
pub struct Program {
    pub files: Vec<File>,
    paths: HashMap<PathBuf, usize>,
    pub prelude: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Def {
    Local(usize, usize),
    Item(usize, usize),
    Module(usize),
}

/// What a value is known to be: a type written in a file, or a struct or
/// enum named as such.
#[derive(Debug)]
pub enum Ty {
    Value(usize, String),
    Static(usize, usize),
}

/// The file of the program that declares what the compiler builds in: `Vec`,
/// `String`, the methods of `str`, slices and arrays, integers, `T?` and `T!` as `Str`,
/// `Slice<T>`, `Int<T>`, `Optional<T, U>` (`U` is `T` read through a
/// reference) and `Result<T>`, the print functions, `assert` and `replace`.
pub const BUILTINS: usize = 0;

const INTEGERS: [&str; 9] = [
    "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "usize",
];

/// The built-in struct a written type is, and its type arguments.
fn builtin(ty: &str) -> Option<(&'static str, Vec<&str>)> {
    let ty = strip(ty);
    if let Some(inner) = ty.strip_suffix('?') {
        return Some(("Optional", vec![unparen(inner), strip(inner)]));
    }
    if let Some(inner) = ty.strip_suffix('!') {
        return Some(("Result", vec![unparen(inner)]));
    }
    if let Some(inner) = ty.strip_prefix('[').and_then(|ty| ty.strip_suffix(']')) {
        return Some(("Slice", vec![inner]));
    }
    if INTEGERS.contains(&ty) {
        return Some(("Int", vec![ty]));
    }
    match generic(ty) {
        ("Array", args) if !args.is_empty() => Some(("Slice", vec![args[0]])),
        ("Vec", args) if args == ["u8"] => Some(("String", args)),
        ("String", _) => Some(("String", vec!["u8"])),
        ("str", _) => Some(("Str", vec!["u8"])),
        _ => None,
    }
}

pub fn type_args(ty: &str) -> Vec<&str> {
    builtin(ty).map_or_else(|| generic(strip(ty)).1, |b| b.1)
}

/// `ty` with each type parameter in `params` replaced by its argument, a
/// reference in parentheses where a `?` or `!` follows, as `(&T)?`.
pub fn substitute(ty: &str, params: &[String], args: &[&str]) -> String {
    let mut found = String::new();
    let mut last = 0;
    for token in lex(ty) {
        let name = &ty[token.span.start..token.span.end];
        if let Some(arg) = params
            .iter()
            .position(|p| p == name)
            .and_then(|at| args.get(at))
        {
            found += &ty[last..token.span.start];
            let wrapped =
                ty[token.span.end..].starts_with(['?', '!']) && arg.starts_with(['&', '*']);
            match wrapped {
                true => found += &format!("({arg})"),
                false => found += arg,
            }
            last = token.span.end;
        }
    }
    found + &ty[last..]
}

impl Program {
    /// Parse `roots`, the modules they import, transitively, and the prelude
    /// in `std`, reading each file with `read`. Imports resolve against the
    /// directory of the root that reached them, as the compiler's do.
    pub fn load(
        roots: &[PathBuf],
        std: Option<&Path>,
        read: impl Fn(&Path) -> Option<String>,
    ) -> Self {
        Self::build(roots, std, |path| read(path).map(|s| Source::new(&s)))
    }

    pub fn build(
        roots: &[PathBuf],
        std: Option<&Path>,
        mut read: impl FnMut(&Path) -> Option<Source>,
    ) -> Self {
        thread_local! {
            static BUILTIN: Source = Source::new(include_str!("builtins.zr"));
        }
        let Source { text, module } = BUILTIN.with(Clone::clone);
        let builtins = File {
            path: PathBuf::new(),
            text,
            module,
            std: true,
            imports: Vec::new(),
        };
        let mut program = Program {
            files: vec![builtins],
            paths: HashMap::new(),
            prelude: None,
        };
        let mut queue = Vec::new();
        if let Some(std) = std {
            let path = std.join("builtin.zr");
            program.prelude = program.add(path, &mut read, true);

            for path in modules(std) {
                if let Some(at) = program.add(path, &mut read, true) {
                    queue.push((at, std.to_path_buf()));
                }
            }
        }
        for root in roots {
            if program.find(root).is_none()
                && let Some(at) = program.add(root.clone(), &mut read, false)
            {
                queue.push((at, base(root, &program.files[at].module, &mut read)));
            }
        }
        while let Some((at, dir)) = queue.pop() {
            for k in 0..program.files[at].module.imports.len() {
                let path = &program.files[at].module.imports[k].path;
                let (base, rest) = match (path.split_first(), std) {
                    (Some((first, rest)), Some(std)) if first == "std" => (std, rest),
                    _ => (dir.as_path(), &path[..]),
                };
                let file = base.join(rest.join("/")).with_extension("zr");
                let target = program.find(&file).or_else(|| {
                    let std = std.is_some_and(|std| file.starts_with(std));
                    let added = program.add(file, &mut read, std)?;
                    queue.push((added, dir.clone()));
                    Some(added)
                });
                program.files[at].imports.push(target);
            }
        }
        program
    }

    fn add(
        &mut self,
        path: PathBuf,
        mut read: impl FnMut(&Path) -> Option<Source>,
        std: bool,
    ) -> Option<usize> {
        if let Some(at) = self.find(&path) {
            return Some(at);
        }
        let Source { text, module } = read(&path)?;
        self.paths.insert(path.clone(), self.files.len());
        self.files.push(File {
            module,
            path,
            text,
            std,
            imports: Vec::new(),
        });
        Some(self.files.len() - 1)
    }

    pub fn find(&self, path: &Path) -> Option<usize> {
        self.paths.get(path).copied()
    }

    pub fn text(&self, file: usize, span: Span) -> &str {
        &self.files[file].text[span.start..span.end]
    }

    /// The item of `file` called `name`, not a field, method or variant.
    pub fn top_item(&self, file: usize, name: &str) -> Option<usize> {
        let items = &self.files[file].module.items;
        items
            .iter()
            .position(|item| item.owner.is_none() && item.name == name)
    }

    pub fn children(&self, file: usize, owner: usize) -> impl Iterator<Item = usize> + '_ {
        let items = &self.files[file].module.items;
        (0..items.len()).filter(move |&at| items[at].owner == Some(owner))
    }

    fn child(&self, file: usize, owner: usize, name: &str) -> Option<Def> {
        let mut children = self.children(file, owner);
        let found = children.find(|&at| self.files[file].module.items[at].name == name)?;
        Some(Def::Item(file, found))
    }

    /// The member `name` of `owner`: its method when `called`, else its
    /// field, as a struct may have both.
    fn member(&self, file: usize, owner: usize, name: &str, called: bool) -> Option<Def> {
        let items = &self.files[file].module.items;
        let named: Vec<usize> = self
            .children(file, owner)
            .filter(|&at| items[at].name == name)
            .collect();
        let wanted = named
            .iter()
            .find(|&&at| (items[at].kind == ItemKind::Method) == called);
        Some(Def::Item(file, *wanted.or(named.first())?))
    }

    pub fn sequence_base(&self, owner: usize) -> Option<usize> {
        let base = match self.files[BUILTINS].module.items[owner].name.as_str() {
            "String" => "Vec",
            "Str" => "Slice",
            _ => return None,
        };
        self.top_item(BUILTINS, base)
    }

    /// The innermost scope of `file` around `offset`.
    pub fn scope_at(&self, file: usize, offset: usize) -> Option<usize> {
        let scopes = &self.files[file].module.scopes;
        (0..scopes.len())
            .filter(|&at| scopes[at].span.start < offset && offset <= scopes[at].span.end)
            .max_by_key(|&at| scopes[at].span.start)
    }

    /// The locals visible at `offset`, innermost and latest first.
    pub fn locals_at(&self, file: usize, offset: usize) -> Vec<usize> {
        let module = &self.files[file].module;
        let mut found = Vec::new();
        let mut scope = self.scope_at(file, offset);
        while let Some(at) = scope {
            let mut here: Vec<usize> = (0..module.locals.len())
                .filter(|&l| module.locals[l].scope == at && module.locals[l].from <= offset)
                .collect();
            here.sort_by_key(|&l| std::cmp::Reverse(module.locals[l].from));
            found.extend(here);
            scope = module.scopes[at].parent;
        }
        found
    }

    /// What `name` means at `offset` in `file`: a local, else a global.
    /// In a type only type parameters are locals, elsewhere they never are.
    fn lookup(&self, file: usize, name: &str, offset: usize, in_type: bool) -> Option<Def> {
        let locals = &self.files[file].module.locals;
        let local = self.locals_at(file, offset).into_iter().find(|&l| {
            locals[l].name == name && (locals[l].kind == LocalKind::TypeParam) == in_type
        });
        match local {
            Some(l) => Some(Def::Local(file, l)),
            None => self.global(file, name),
        }
    }

    /// An item of `file`, one it imports by name, one of the prelude, or a
    /// module it imports.
    pub fn global(&self, file: usize, name: &str) -> Option<Def> {
        if let Some(at) = self.top_item(file, name) {
            return Some(Def::Item(file, at));
        }
        let imports = &self.files[file].module.imports;
        let targets = || imports.iter().zip(&self.files[file].imports);
        for (import, target) in targets() {
            if let Some(&target) = target
                .as_ref()
                .filter(|_| import.symbols.iter().any(|s| s == name))
                && let Some(at) = self.top_item(target, name)
            {
                return Some(Def::Item(target, at));
            }
        }
        for shared in self.prelude.into_iter().chain([BUILTINS]) {
            if let Some(at) = self.top_item(shared, name)
                && self.files[shared].module.items[at].is_pub
            {
                return Some(Def::Item(shared, at));
            }
        }
        let module =
            targets().find(|(import, _)| import.path.last().is_some_and(|last| last == name));
        module.and_then(|(_, target)| *target).map(Def::Module)
    }

    /// The struct or enum a written type names, seen through references,
    /// pointers and parentheses.
    fn named_type(&self, file: usize, ty: &str) -> Option<(usize, usize)> {
        if let Some((name, _)) = builtin(ty) {
            return Some((BUILTINS, self.top_item(BUILTINS, name)?));
        }
        let (base, _) = generic(strip(ty));
        let def = match base.split_once("::") {
            Some((module, name)) => match self.global(file, module)? {
                Def::Module(target) => Def::Item(target, self.top_item(target, name)?),
                _ => return None,
            },
            None => self.global(file, base)?,
        };
        match def {
            Def::Item(f, at) => Some((f, at)),
            _ => None,
        }
    }

    /// What the use `at` of `file` refers to.
    pub fn resolve(&self, file: usize, at: usize) -> Option<Def> {
        self.resolve_in(file, at, 0)
    }

    fn resolve_in(&self, file: usize, at: usize, depth: usize) -> Option<Def> {
        let module = &self.files[file].module;
        let used = &module.uses[at];
        let name = self.text(file, used.span);
        match &used.kind {
            UseKind::Name => self.lookup(file, name, used.span.start, false),
            UseKind::Type => self.lookup(file, name, used.span.start, true),
            UseKind::Member { object, .. } => {
                let called = self.files[file].text[used.span.end..]
                    .trim_start()
                    .starts_with('(');
                match self.type_of_in(file, object, depth + 1)? {
                    Ty::Value(f, ty) => match self.named_type(f, &ty) {
                        Some((f, owner)) => self.member(f, owner, name, called).or_else(|| {
                            if f != BUILTINS {
                                return None;
                            }
                            self.member(f, self.sequence_base(owner)?, name, called)
                        }),
                        None => self
                            .bounds(file, &ty, used.span.start)
                            .into_iter()
                            .find_map(|(f, owner)| self.member(f, owner, name, called)),
                    },
                    Ty::Static(f, owner) => self.member(f, owner, name, called),
                }
            }
            UseKind::Path { qualifier, .. } => {
                match self.resolve_in(file, *qualifier, depth + 1)? {
                    Def::Module(target) => Some(Def::Item(target, self.top_item(target, name)?)),
                    Def::Item(f, owner) => self.child(f, owner, name),
                    Def::Local(..) => None,
                }
            }
            UseKind::Field { owner } => match self.resolve_in(file, *owner, depth + 1)? {
                Def::Item(f, owner) => self.child(f, owner, name),
                _ => None,
            },
            UseKind::Module(k) => self.files[file].imports[*k].map(Def::Module),
            UseKind::Symbol(k) => {
                let target = self.files[file].imports[*k]?;
                Some(Def::Item(target, self.top_item(target, name)?))
            }
        }
    }

    /// The type of what `chain` ends in, as far as the source spells it.
    pub fn type_of(&self, file: usize, chain: &Chain) -> Option<Ty> {
        self.type_of_in(file, chain, 0)
    }

    fn type_of_in(&self, file: usize, chain: &Chain, depth: usize) -> Option<Ty> {
        if depth > 32 {
            return None;
        }
        let mut ops = chain.ops.as_slice();
        let Some(at) = chain.at else {
            if chain.parts.is_empty() {
                let ty = chain.ty.clone().filter(|ty| ty != "None")?;
                return self.apply(Ty::Value(file, ty), ops);
            }
            let mut parts = Vec::new();
            for part in &chain.parts {
                let Ty::Value(_, ty) = self.type_of_in(file, part, depth + 1)? else {
                    return None;
                };
                parts.push(ty);
            }
            return self.apply(Ty::Value(file, format!("({})", parts.join(", "))), ops);
        };
        if let Some(number) = self.limit(file, at, depth) {
            return self.apply(Ty::Value(file, number.to_string()), ops);
        }
        let called = ops.first() == Some(&Op::Call);
        let receiver = match &self.files[file].module.uses[at].kind {
            UseKind::Member { object, .. } => self.type_of_in(file, object, depth + 1),
            _ => None,
        };
        let ty = match self.resolve_in(file, at, depth + 1) {
            Some(Def::Local(f, l)) => self.local_type(f, l, depth + 1)?,
            Some(Def::Item(f, i)) => {
                let item = &self.files[f].module.items[i];
                match item.kind {
                    ItemKind::Struct | ItemKind::Enum if ops.first() == Some(&Op::Literal) => {
                        ops = &ops[1..];
                        Ty::Value(f, self.literal_type(file, f, i, chain, depth))
                    }
                    ItemKind::Struct | ItemKind::Enum => Ty::Static(f, i),
                    ItemKind::Variant => {
                        if called {
                            ops = &ops[1..];
                        }
                        Ty::Value(f, self.files[f].module.items[item.owner?].name.clone())
                    }
                    ItemKind::Const => match &item.ty {
                        Some(ty) => Ty::Value(f, ty.clone()),
                        None => self.type_of_in(f, item.value.as_ref()?, depth + 1)?,
                    },
                    ItemKind::Field => self.on_receiver(f, i, item.ty.as_ref()?, receiver),
                    ItemKind::Fn | ItemKind::Method if called => {
                        ops = &ops[1..];
                        let ty = self.on_receiver(f, i, item.ty.as_ref()?, receiver);
                        match &chain.type_args {
                            Some(args) => {
                                let Ty::Value(_, written) = &ty else {
                                    return None;
                                };
                                let items = &self.files[f].module.items;
                                let owner = item.owner.map(|o| &items[o].type_params);
                                let params = match owner {
                                    Some(params) if item.type_params.is_empty() => params,
                                    _ => &item.type_params,
                                };
                                Ty::Value(file, substitute(written, params, &generic(args).1))
                            }
                            None => self.args_given(file, at, f, i, ty, depth),
                        }
                    }
                    _ => return None,
                }
            }
            None if called && self.text(file, self.files[file].module.uses[at].span) == "copy" => {
                ops = &ops[1..];
                let Some(Ty::Value(f, ty)) = receiver else {
                    return None;
                };
                Ty::Value(f, strip(&ty).to_string())
            }
            None if called && self.text(file, self.files[file].module.uses[at].span) == "Some" => {
                ops = &ops[1..];
                let calls = &self.files[file].module.calls;
                let (_, given) = calls.iter().find(|(c, _)| *c == at)?;
                let Ty::Value(f, inner) = self.type_of_in(file, &given.first()?.1, depth + 1)?
                else {
                    return None;
                };
                Ty::Value(f, format!("{inner}?"))
            }
            Some(Def::Module(_)) | None => return None,
        };
        self.apply(ty, ops)
    }

    /// The number type `i32.MAX` or `f64.MIN` names, when the use `at` is one.
    fn limit(&self, file: usize, at: usize, depth: usize) -> Option<&str> {
        let uses = &self.files[file].module.uses;
        let UseKind::Member { object, .. } = &uses[at].kind else {
            return None;
        };
        let named = matches!(self.text(file, uses[at].span), "MAX" | "MIN");
        named
            .then(|| self.number_type(file, object, depth))
            .flatten()
    }

    /// The number type `object` names, as `i32` in `i32.MAX`.
    pub fn number_type(&self, file: usize, object: &Chain, depth: usize) -> Option<&str> {
        let base = object.at.filter(|_| object.ops.is_empty())?;
        let number = self.text(file, self.files[file].module.uses[base].span);
        let primitive = PRIMITIVES.contains(&number) && !matches!(number, "bool" | "void");
        (primitive && self.resolve_in(file, base, depth + 1).is_none()).then_some(number)
    }

    /// `ty` after indexing, unwrapping, taking references and dereferencing.
    /// A reference to a slice just taken is that slice, `&var` making it
    /// mutable.
    fn apply(&self, mut ty: Ty, ops: &[Op]) -> Option<Ty> {
        for (at, op) in ops.iter().enumerate() {
            let Ty::Value(f, written) = ty else {
                return None;
            };
            let sliced = at > 0 && ops[at - 1] == Op::Slice;
            let written = match op {
                Op::Ref if sliced => written,
                Op::RefVar if sliced => format!("&var {}", written.strip_prefix('&')?),
                Op::List => format!("Vec<{written}>"),
                Op::Array(count) => format!("Array<{written}, {count}>"),
                Op::Optional if written.ends_with('?') => written,
                Op::Optional => format!("{written}?"),
                Op::Index => element(&written)?,
                Op::Part(at) => part(&written, *at)?,
                Op::Slice => match strip(&written) {
                    "str" | "String" => "str".to_string(),
                    _ => format!("&[{}]", element(&written)?),
                },
                Op::Unwrap => unparen(strip(&written).strip_suffix(['?', '!'])?).to_string(),
                Op::Ref => format!("&{written}"),
                Op::RefVar => format!("&var {written}"),
                Op::Deref => {
                    let inner = written.trim().strip_prefix("&var ");
                    inner
                        .or(written.trim().strip_prefix(['&', '*']))?
                        .to_string()
                }
                _ => return None,
            };
            ty = Ty::Value(f, written);
        }
        Some(ty)
    }

    /// The type `base<..>` a plain function called at `callee` with `given`
    /// takes `local` as, by itself or by reference, as `Vec<i64>` from
    /// `fn total(v: &Vec<i64>)`.
    fn passed(
        &self,
        file: usize,
        local: usize,
        callee: usize,
        given: &[(usize, Chain)],
        base: &str,
        depth: usize,
    ) -> Option<Ty> {
        let Some(Def::Item(f, at)) = self.resolve_in(file, callee, depth + 1) else {
            return None;
        };
        let function = &self.files[f].module.items[at];
        if !function.type_params.is_empty() {
            return None;
        }
        function
            .params
            .iter()
            .zip(given)
            .find_map(|(param, (_, arg))| {
                let plain = arg.ops.iter().all(|op| matches!(op, Op::Ref | Op::RefVar));
                let named = arg.at.and_then(|at| self.resolve_in(file, at, depth + 1));
                let param = strip(param.split_once(':')?.1);
                (plain && named == Some(Def::Local(file, local)) && generic(param).0 == base)
                    .then(|| Ty::Value(f, param.to_string()))
            })
    }

    /// The type a literal of the struct `item` of `f` makes: its name, with
    /// the type arguments its field values give, as `Pair<i32>`.
    fn literal_type(
        &self,
        file: usize,
        f: usize,
        item: usize,
        chain: &Chain,
        depth: usize,
    ) -> String {
        let declared = &self.files[f].module.items[item];
        if declared.type_params.is_empty() {
            return declared.name.clone();
        }
        let mut written = Vec::new();
        let mut given = Vec::new();
        for (name, value) in chain.fields.iter().zip(&chain.parts) {
            let field = self
                .children(f, item)
                .find(|&at| self.files[f].module.items[at].name == *name);
            if let Some(ty) = field.and_then(|at| self.files[f].module.items[at].ty.clone()) {
                written.push(format!("{name}: {ty}"));
                given.push((0, value.clone()));
            }
        }
        let found = self.bound(file, &declared.type_params, &written, &given, depth);
        let args: Vec<String> = found
            .into_iter()
            .zip(&declared.type_params)
            .map(|(found, param)| found.unwrap_or_else(|| param.clone()))
            .collect();
        format!("{}<{}>", declared.name, args.join(", "))
    }

    /// What the arguments `given` for parameters written as `written` say
    /// each type parameter in `params` is; those passed as numbers written
    /// out count last, since they take the type of the others.
    fn bound(
        &self,
        file: usize,
        params: &[String],
        written: &[String],
        given: &[(usize, Chain)],
        depth: usize,
    ) -> Vec<Option<String>> {
        let mut found = vec![None; params.len()];
        for numbers in [false, true] {
            for (param, (_, arg)) in written.iter().zip(given) {
                let param = param.split_once(':').map_or("", |(_, ty)| ty);
                if let (false, Some(returned)) = (numbers, closure_result(param))
                    && arg.ops.last() == Some(&Op::Closure)
                {
                    let mut result = arg.clone();
                    result.ops.pop();
                    if let Some(Ty::Value(_, ty)) = self.type_of_in(file, &result, depth + 1) {
                        bind(returned, &ty, params, &mut found);
                    }
                    continue;
                }
                if arg.is_number() == numbers
                    && let Some(Ty::Value(_, arg)) = self.type_of_in(file, arg, depth + 1)
                {
                    bind(param, &arg, params, &mut found);
                }
            }
        }
        found
    }

    /// `ty`, what the call `callee` to the generic function `item` of `f`
    /// gives, with its type parameters replaced by the types of the
    /// arguments passed for them as they are, as `T` in `id(3)` is `i32`.
    /// `parse()` reads an `i32` when nothing says otherwise.
    fn args_given(
        &self,
        file: usize,
        callee: usize,
        f: usize,
        item: usize,
        ty: Ty,
        depth: usize,
    ) -> Ty {
        let function = &self.files[f].module.items[item];
        let Ty::Value(_, written) = &ty else {
            return ty;
        };
        if function.type_params.is_empty() {
            return ty;
        }
        let module = &self.files[file].module;
        let given = module
            .calls
            .iter()
            .find(|(c, _)| *c == callee)
            .map(|(_, given)| given);
        let params = &function.type_params;
        let given = given.map_or(&[][..], |given| given);
        let mut found = self.bound(file, params, &function.params, given, depth);
        if function.name == "parse" {
            found[0].get_or_insert_with(|| "i32".to_string());
        }
        let found: Vec<String> = found
            .into_iter()
            .zip(params)
            .map(|(found, param)| found.unwrap_or_else(|| param.clone()))
            .collect();
        let args: Vec<&str> = found.iter().map(String::as_str).collect();
        let substituted = substitute(written, &function.type_params, &args);
        match substituted == *written {
            true => ty,
            false => Ty::Value(file, substituted),
        }
    }

    /// The type a local is given by the source: written, initialized from,
    /// walked by a `for`, or taken out of a payload by a pattern.
    pub fn local_type(&self, file: usize, local: usize, depth: usize) -> Option<Ty> {
        let hint = self.files[file].module.locals[local].hint.as_ref()?;
        if let Hint::Counter(_) = hint
            && let Some(ty) = self.counter_use(file, local, depth)
        {
            return Some(ty);
        }
        let ty = self.hint_type(file, hint, depth)?;
        Some(self.first_use(file, local, &ty, depth).unwrap_or(ty))
    }

    /// The integer type the first call after the counter `local` that is
    /// given it whole asks for, as `v.push(i)` on a `Vec<i64>`.
    fn counter_use(&self, file: usize, local: usize, depth: usize) -> Option<Ty> {
        let module = &self.files[file].module;
        let declared = module.locals[local].span.end;
        let whole = |arg: &Chain| {
            arg.ops.is_empty()
                && arg.at.and_then(|at| self.resolve_in(file, at, depth + 1))
                    == Some(Def::Local(file, local))
        };
        module
            .calls
            .iter()
            .filter(|(callee, _)| module.uses[*callee].span.start > declared)
            .find_map(|(callee, given)| {
                let at = given.iter().position(|(_, arg)| whole(arg))?;
                let Def::Item(f, function) = self.resolve_in(file, *callee, depth + 1)? else {
                    return None;
                };
                let params = &self.files[f].module.items[function].params;
                let param = params.get(at)?.split_once(':')?.1.trim();
                let receiver = match &module.uses[*callee].kind {
                    UseKind::Member { object, .. } => self.type_of_in(file, object, depth + 1),
                    _ => None,
                };
                let Ty::Value(f, ty) = self.on_receiver(f, function, param, receiver) else {
                    return None;
                };
                INTEGERS.contains(&ty.as_str()).then_some(Ty::Value(f, ty))
            })
    }

    /// For `var x = T.new()`, whose `ty` still names `T`'s own parameters:
    /// `T` with what the first call on `x` that takes them as they are says,
    /// as `x.push((1, p))` makes a `Vec<(i32, Pos)>`.
    fn first_use(&self, file: usize, local: usize, ty: &Ty, depth: usize) -> Option<Ty> {
        let Ty::Value(f, written) = ty else {
            return None;
        };
        let (base, args) = generic(strip(written));
        let (sf, owner) = self.struct_of(*f, written)?;
        let params = &self.files[sf].module.items[owner].type_params;
        if args.is_empty() || args != *params || depth > 16 {
            return None;
        }
        let module = &self.files[file].module;
        let declared = module.locals[local].span.end;
        for (callee, given) in &module.calls {
            let used = &module.uses[*callee];
            if used.span.start <= declared {
                continue;
            }
            let UseKind::Member { object, .. } = &used.kind else {
                if let Some(ty) = self.passed(file, local, *callee, given, base, depth) {
                    return Some(ty);
                }
                continue;
            };
            let on_local = object.ops.is_empty()
                && object
                    .at
                    .and_then(|at| self.resolve_in(file, at, depth + 1))
                    == Some(Def::Local(file, local));
            let name = self.text(file, used.span);
            let Some(Def::Item(mf, method)) = on_local
                .then(|| self.member(sf, owner, name, true))
                .flatten()
            else {
                continue;
            };
            let written = &self.files[mf].module.items[method].params;
            let found = self.bound(file, params, written, given, depth + 8);
            if let Some(found) = found.into_iter().collect::<Option<Vec<_>>>() {
                return Some(Ty::Value(file, format!("{base}<{}>", found.join(", "))));
            }
        }
        None
    }

    fn hint_type(&self, file: usize, hint: &Hint, depth: usize) -> Option<Ty> {
        match hint {
            Hint::Written(ty) => Some(Ty::Value(file, ty.clone())),
            Hint::Value(chain) | Hint::Counter(chain) => self.type_of_in(file, chain, depth),
            Hint::Element(chain) => match self.type_of_in(file, chain, depth)? {
                Ty::Value(f, ty) => Some(Ty::Value(f, element(&ty)?)),
                _ => None,
            },
            Hint::Argument { callee, arg, param } => {
                let Def::Item(f, function) = self.resolve_in(file, *callee, depth + 1)? else {
                    return None;
                };
                let items = &self.files[f].module.items;
                let written = items[function].params.get(*arg)?.split_once(':')?.1;
                let ty = closure_params(written)?.get(*param)?.clone();
                let owner = items[function]
                    .owner
                    .map_or(&[][..], |o| &items[o].type_params[..]);
                let generic = items[function].type_params.iter().chain(owner);
                let named =
                    |p: &String| lex(&ty).iter().any(|t| &ty[t.span.start..t.span.end] == p);
                (!generic.clone().any(named)).then_some(Ty::Value(f, ty))
            }
            Hint::Part(whole, at) => match self.hint_type(file, whole, depth)? {
                Ty::Value(f, ty) => Some(Ty::Value(f, part(&ty, *at)?)),
                _ => None,
            },
            Hint::Payload {
                variant,
                index,
                subject,
            } => {
                if let Some(Def::Item(f, v)) = self.resolve_in(file, *variant, depth) {
                    let payload = self.files[f].module.items[v].params.get(*index)?;
                    return Some(Ty::Value(f, payload.clone()));
                }
                let name = self.text(file, self.files[file].module.uses[*variant].span);
                let Ty::Value(f, ty) = self.type_of_in(file, subject, depth)? else {
                    return None;
                };
                let inner = match name {
                    "Some" => strip(&ty).strip_suffix('?')?,
                    "Ok" => strip(&ty).strip_suffix('!')?,
                    "Err" => "i32",
                    _ => return None,
                };
                Some(Ty::Value(f, inner.to_string()))
            }
        }
    }

    pub fn specialize(
        &self,
        file: usize,
        used: usize,
        f: usize,
        member: usize,
        text: &str,
    ) -> String {
        if let UseKind::Member { object, .. } = &self.files[file].module.uses[used].kind
            && let Ty::Value(_, ty) = self.on_receiver(f, member, text, self.type_of(file, object))
        {
            return ty;
        }
        text.to_owned()
    }

    fn on_receiver(&self, file: usize, member: usize, ty: &str, receiver: Option<Ty>) -> Ty {
        let items = &self.files[file].module.items;
        let params = items[member]
            .owner
            .map_or(&[][..], |owner| &items[owner].type_params);
        if let Some(Ty::Value(f, receiver)) = receiver {
            let args = type_args(&receiver);
            let substituted = substitute(ty, params, &args);
            if substituted != ty {
                return Ty::Value(f, substituted);
            }
        }
        Ty::Value(file, ty.to_string())
    }

    /// Whether `.copy()` applies to a value of the struct `owner` of `file`:
    /// it owns memory, in a field or deeper, and has no `drop`.
    pub fn copies(&self, file: usize, owner: usize, depth: usize) -> bool {
        let items = &self.files[file].module.items;
        let has_drop = self
            .children(file, owner)
            .any(|at| items[at].name == "drop");
        !has_drop
            && self.children(file, owner).any(|at| {
                items[at].kind == ItemKind::Field
                    && items[at]
                        .ty
                        .as_deref()
                        .is_some_and(|ty| self.owns(file, ty, depth + 1))
            })
    }

    /// Whether a value of the written type `ty` owns memory on the heap.
    fn owns(&self, file: usize, ty: &str, depth: usize) -> bool {
        let ty = ty.trim();
        if depth > 8 || ty.starts_with(['&', '*']) {
            return false;
        }
        if let Some(inner) = ty.strip_suffix(['?', '!']) {
            return self.owns(file, inner, depth + 1);
        }
        if ty.starts_with('(') {
            return (0..)
                .map_while(|at| part(ty, at))
                .any(|p| self.owns(file, &p, depth + 1));
        }
        match generic(ty) {
            ("Vec" | "String", _) => true,
            ("Array", args) => args
                .first()
                .is_some_and(|elem| self.owns(file, elem, depth + 1)),
            _ => self
                .struct_of(file, ty)
                .is_some_and(|(f, at)| f != BUILTINS && self.copies(f, at, depth + 1)),
        }
    }

    /// The struct a value of type `ty`, written in `file`, is.
    pub fn struct_of(&self, file: usize, ty: &str) -> Option<(usize, usize)> {
        let (f, at) = self.named_type(file, ty)?;
        (self.files[f].module.items[at].kind == ItemKind::Struct).then_some((f, at))
    }

    /// The name at `offset` in `file`, declared or used, and what it means.
    pub fn at(&self, file: usize, offset: usize) -> Option<(Span, Def)> {
        let module = &self.files[file].module;
        let items = module.items.iter().enumerate();
        let item = items.map(|(at, item)| (item.name_span, Def::Item(file, at)));
        let locals = module.locals.iter().enumerate();
        let local = locals.map(|(at, local)| (local.span, Def::Local(file, at)));
        if let Some(found) = item.chain(local).find(|(span, _)| span.touches(offset)) {
            return Some(found);
        }
        let used = (0..module.uses.len()).find(|&at| {
            let span = module.uses[at].span;
            span.start < span.end && span.touches(offset)
        })?;
        Some((module.uses[used].span, self.resolve(file, used)?))
    }

    /// What the name at `offset` means, or for a member of a value whose
    /// type is unknown, every field and method so named of a struct the
    /// program declares.
    pub fn meanings(&self, file: usize, offset: usize) -> Option<(Span, Vec<Def>)> {
        if let Some((span, def)) = self.at(file, offset) {
            return Some((span, vec![def]));
        }
        let used = self.files[file].module.uses.iter().find(|used| {
            matches!(used.kind, UseKind::Member { .. }) && used.span.touches(offset)
        })?;
        let name = self.text(file, used.span);
        let mut found = Vec::new();
        let seen = |f: usize| {
            f == file || self.prelude == Some(f) || self.files[file].imports.contains(&Some(f))
        };
        for (f, source) in self
            .files
            .iter()
            .enumerate()
            .skip(BUILTINS + 1)
            .filter(|&(f, _)| seen(f))
        {
            let items = &source.module.items;
            for (at, item) in items.iter().enumerate() {
                let member = matches!(item.kind, ItemKind::Field | ItemKind::Method);
                let of_struct = item
                    .owner
                    .is_some_and(|o| items[o].kind == ItemKind::Struct);
                if member && of_struct && item.name == name {
                    found.push(Def::Item(f, at));
                }
            }
        }
        (!found.is_empty()).then_some((used.span, found))
    }

    /// Where `def` is declared.
    pub fn declared(&self, def: Def) -> (usize, Span) {
        match def {
            Def::Local(f, at) => (f, self.files[f].module.locals[at].span),
            Def::Item(f, at) => (f, self.files[f].module.items[at].name_span),
            Def::Module(f) => (f, Span::default()),
        }
    }

    /// Reparse only edited files. A rename keeps declaration indices stable,
    /// so comparing bindings also catches uses captured by the new name.
    pub fn rename(&self, def: Def, name: &str) -> Option<Vec<(usize, Span)>> {
        let tokens = lex(name);
        let [token] = tokens.as_slice() else {
            return None;
        };
        if token.kind != Kind::Ident
            || token.span.end - token.span.start != name.len()
            || name == "_"
            || PRIMITIVES.contains(&name)
        {
            return None;
        }
        match def {
            Def::Item(f, i) => {
                let items = &self.files[f].module.items;
                if items.iter().enumerate().any(|(j, item)| {
                    i != j
                        && item.owner == items[i].owner
                        && item.name == name
                        && item.has_self == items[i].has_self
                }) {
                    return None;
                }
            }
            Def::Local(f, i) => {
                let locals = &self.files[f].module.locals;
                let local = &locals[i];
                if local.kind != LocalKind::Var
                    && locals.iter().enumerate().any(|(j, other)| {
                        i != j
                            && other.scope == local.scope
                            && other.kind == local.kind
                            && other.name == name
                    })
                {
                    return None;
                }
            }
            Def::Module(_) => return None,
        }
        let mut edits = self.occurrences(def);
        edits.sort_unstable_by_key(|(f, span)| (*f, span.start));
        edits.dedup();
        let mut next = self.clone();
        for group in edits.chunk_by(|a, b| a.0 == b.0) {
            let file = &mut next.files[group[0].0];
            let mut text = file.text.to_string();
            for (_, span) in group.iter().rev() {
                text.replace_range(span.start..span.end, name);
            }
            let updated = Source::new(&text);
            if updated.module.errors.len() > file.module.errors.len()
                || updated.module.items.len() != file.module.items.len()
                || updated.module.locals.len() != file.module.locals.len()
                || updated.module.uses.len() != file.module.uses.len()
            {
                return None;
            }
            file.text = updated.text;
            file.module = updated.module;
        }
        for (f, file) in next.files.iter().enumerate().filter(|(_, file)| !file.std) {
            for (at, used) in file.module.uses.iter().enumerate() {
                if next.text(f, used.span) == name && self.resolve(f, at) != next.resolve(f, at) {
                    return None;
                }
            }
        }
        Some(edits)
    }

    /// Every name in the program that refers to `def`, its declaration first.
    pub fn occurrences(&self, def: Def) -> Vec<(usize, Span)> {
        let mut found = match def {
            Def::Module(_) => Vec::new(),
            _ => vec![self.declared(def)],
        };
        let (file, span) = self.declared(def);
        let name = self.text(file, span);
        for (f, file) in self.files.iter().enumerate() {
            for (at, used) in file.module.uses.iter().enumerate() {
                if used.span.start < used.span.end
                    && (name.is_empty() || self.text(f, used.span) == name)
                    && self.resolve(f, at) == Some(def)
                {
                    found.push((f, used.span));
                }
            }
        }
        found
    }

    /// `def` as hover documents it: its owner and declaration
    /// in a code block, then its doc comment.
    pub fn markdown(&self, def: Def) -> String {
        let mut code = self.describe(def);
        let mut docs = "";
        if let Def::Item(f, at) = def {
            let items = &self.files[f].module.items;
            if let (Some(owner), ItemKind::Field | ItemKind::Method) =
                (items[at].owner, items[at].kind)
            {
                code = format!("{}\n{code}", items[owner].name);
            }
            docs = &items[at].docs;
        }
        match docs.is_empty() {
            true => format!("```zeru\n{code}\n```"),
            false => format!("```zeru\n{code}\n```\n\n---\n\n{docs}"),
        }
    }

    /// The declaration `def` names, as hover shows it.
    /// The traits that bound `ty` where it is a type parameter in scope at
    /// `offset` of `file`, as `Named` for `T` in `fn greet<T: Named>`.
    pub fn bounds(&self, file: usize, ty: &str, offset: usize) -> Vec<(usize, usize)> {
        let Some(Def::Local(f, local)) = self.lookup(file, strip(ty), offset, true) else {
            return Vec::new();
        };
        let decl = &self.files[f].module.locals[local].decl;
        let Some((_, bounds)) = decl.split_once(':') else {
            return Vec::new();
        };
        bounds
            .split('+')
            .filter_map(|bound| self.named_type(f, bound.trim()))
            .filter(|&(tf, at)| self.files[tf].module.items[at].kind == ItemKind::Trait)
            .collect()
    }

    /// The type of local `at` of `file` as the file writes it, unless part of
    /// it is not known, as a type parameter no argument filled.
    pub fn shown_local(&self, file: usize, at: usize) -> Option<String> {
        let Some(Ty::Value(from, ty)) = self.local_type(file, at, 0) else {
            return None;
        };
        let offset = self.files[file].module.locals[at].span.start;
        let known = lex(&ty).iter().all(|token| {
            let name = &ty[token.span.start..token.span.end];
            let word = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
            !word
                || ty[..token.span.start].trim_end().ends_with("::")
                || PRIMITIVES.contains(&name)
                || matches!(name, "Array" | "var" | "fn")
                || self.lookup(file, name, offset, true).is_some()
                || self.named_type(from, name).is_some()
                || self.named_type(file, name).is_some()
        });
        known.then(|| self.shown(file, from, &ty))
    }

    /// The type `ty`, written in file `from`, as file `file` writes it: a
    /// struct or enum of a module it imports whole qualified by that module,
    /// as `fs::File`.
    pub fn shown(&self, file: usize, from: usize, ty: &str) -> String {
        let module = &self.files[file].module;
        let mut out = String::new();
        let mut last = 0;
        for token in lex(ty) {
            let name = &ty[token.span.start..token.span.end];
            let qualified = ty[..token.span.start].trim_end().ends_with("::");
            let Some((target, _)) = self.named_type(from, name).filter(|_| !qualified) else {
                continue;
            };
            let imported = module.imports.iter().zip(&self.files[file].imports);
            let mut whole = None;
            for (import, _) in imported.filter(|(_, to)| **to == Some(target)) {
                if import.symbols.iter().any(|symbol| symbol == name) {
                    whole = None;
                    break;
                }
                whole = whole.or(import.path.last());
            }
            if let Some(prefix) = whole.filter(|_| target != file) {
                out += &ty[last..token.span.start];
                out += &format!("{prefix}::{name}");
                last = token.span.end;
            }
        }
        out + &ty[last..]
    }

    pub fn describe(&self, def: Def) -> String {
        match def {
            Def::Local(f, at) => {
                let local = &self.files[f].module.locals[at];
                match self.shown_local(f, at) {
                    Some(ty) if !local.decl.contains(':') => format!("{}: {ty}", local.decl),
                    _ => local.decl.clone(),
                }
            }
            Def::Item(f, at) => {
                let items = &self.files[f].module.items;
                match (items[at].kind, items[at].owner) {
                    (ItemKind::Variant, Some(owner)) => {
                        format!("{}::{}", items[owner].name, items[at].decl)
                    }
                    _ => items[at].decl.clone(),
                }
            }
            Def::Module(f) => format!("module {}", self.files[f].path.display()),
        }
    }
}

/// Every module under `dir`, loaded so completion can offer to import them.
/// The folder the imports of the module at `path` resolve against. The
/// compiler resolves them from the folder of the file it compiles, so a
/// module in a subfolder that imports a sibling of that file belongs to a
/// folder above its own: the nearest one that holds every module it imports
/// outside `std`.
pub fn base<T>(path: &Path, module: &Module, mut read: impl FnMut(&Path) -> Option<T>) -> PathBuf {
    let own = path.parent().unwrap_or(Path::new(""));
    let local: Vec<_> = module
        .imports
        .iter()
        .filter(|import| import.path.first().is_some_and(|first| first != "std"))
        .collect();
    own.ancestors()
        .find(|dir| {
            local
                .iter()
                .all(|import| read(&dir.join(import.path.join("/")).with_extension("zr")).is_some())
        })
        .unwrap_or(own)
        .to_path_buf()
}

pub fn modules(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.') && !matches!(&*name, "target" | "build" | "node_modules")
                {
                    dirs.push(path);
                }
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "zr") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// `ty` without the parentheses around a single type, as `&T` for `(&T)`.
fn unparen(ty: &str) -> &str {
    let inner = ty
        .trim()
        .strip_prefix('(')
        .and_then(|t| t.strip_suffix(')'));
    inner.filter(|inner| !inner.contains(',')).unwrap_or(ty)
}

/// A type seen through references, pointers and parentheses.
pub fn strip(mut ty: &str) -> &str {
    loop {
        ty = ty.trim();
        if let Some(rest) = ty
            .strip_prefix("&var ")
            .or(ty.strip_prefix('&'))
            .or(ty.strip_prefix('*'))
        {
            ty = rest;
        } else if ty.starts_with('(') && ty.ends_with(')') && !ty.contains(',') {
            ty = &ty[1..ty.len() - 1];
        } else {
            return ty;
        }
    }
}

/// A type's name and its generic arguments: `Vec<Array<i32, 2>>` is `Vec`
/// and `[Array<i32, 2>]`.
pub fn generic(ty: &str) -> (&str, Vec<&str>) {
    let Some((base, rest)) = ty.split_once('<') else {
        return (ty, Vec::new());
    };
    let inner = rest.rsplit_once('>').map_or(rest, |(inner, _)| inner);
    let mut args = Vec::new();
    let (mut depth, mut start) = (0, 0);
    for (at, c) in inner.char_indices() {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                args.push(inner[start..at].trim());
                start = at + 1;
            }
            _ => {}
        }
    }
    args.push(inner[start..].trim());
    (base.trim(), args)
}

/// The parameter types of a function type `fn(A, B) R`.
fn closure_params(ty: &str) -> Option<Vec<String>> {
    let rest = ty.trim().strip_prefix("fn(")?;
    let returned = closure_result(ty)?;
    let inner = rest[..rest.len() - returned.len()]
        .trim_end()
        .strip_suffix(')')?;
    let listed = format!("_<{inner}>");
    Some(
        generic(&listed)
            .1
            .into_iter()
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// What a function type `fn(..) R` returns, `R`.
fn closure_result(ty: &str) -> Option<&str> {
    let rest = ty.trim().strip_prefix("fn(")?;
    let mut depth = 1;
    for (at, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 1 => return Some(rest[at + 1..].trim()),
            ')' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The shape of a type and the types inside it: `Vec` and `[i32]` for
/// `Vec<i32>`, `()` and its parts for a tuple, `[]`, `?` and `!` for a
/// slice, an optional and a result.
fn shape(ty: &str) -> (&str, Vec<String>) {
    let ty = strip(ty);
    if let Some(inner) = ty.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        return ("[]", vec![inner.to_string()]);
    }
    if let Some(inner) = ty.strip_prefix('(').and_then(|t| t.strip_suffix(')')) {
        let listed = format!("_<{inner}>");
        return (
            "()",
            generic(&listed).1.iter().map(|p| p.to_string()).collect(),
        );
    }
    for wrapper in ["?", "!"] {
        if let Some(inner) = ty.strip_suffix(wrapper) {
            return (wrapper, vec![inner.to_string()]);
        }
    }
    let (base, args) = generic(ty);
    (base, args.iter().map(|arg| arg.to_string()).collect())
}

/// Bind each type parameter in `params` that `param`, a written type,
/// holds to what `arg` has in its place, as `T` to `i32` for `(T, T)` and
/// `(i32, i32)`. One bound already keeps what it has.
fn bind(param: &str, arg: &str, params: &[String], found: &mut [Option<String>]) {
    let (param, arg) = (strip(param), strip(arg));
    if let Some(at) = params.iter().position(|p| p == param) {
        found[at].get_or_insert_with(|| arg.to_string());
        return;
    }
    let ((pb, inner), (ab, given)) = (shape(param), shape(arg));
    if pb == ab && inner.len() == given.len() {
        for (param, arg) in inner.iter().zip(&given) {
            bind(param, arg, params, found);
        }
    }
}

/// Part `at` of a tuple type, as `str` is part 1 of `(i32, str)`.
pub fn part(ty: &str, at: usize) -> Option<String> {
    let inner = strip(ty).strip_prefix('(')?.strip_suffix(')')?;
    let listed = format!("_<{inner}>");
    generic(&listed).1.get(at).map(|part| part.to_string())
}

/// The type of an element of a `Vec`, an array, a slice, a `str`, or what
/// `for` gives over a `HashMap` or a `HashSet`.
pub fn element(ty: &str) -> Option<String> {
    let ty = strip(ty);
    if let Some(inner) = ty.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        return Some(inner.to_string());
    }
    match generic(ty) {
        ("Vec" | "Array", args) => args.first().map(|arg| arg.to_string()),
        ("str" | "String", _) => Some("u8".into()),
        ("HashMap", args) => Some(format!("({})", args.join(", "))),
        ("HashSet", args) => args.first().map(|arg| arg.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_split_into_name_and_arguments() {
        assert_eq!(strip("(&var Account)"), "Account");
        assert_eq!(
            generic("HashMap<K, Vec<(i32, i64)>>"),
            ("HashMap", vec!["K", "Vec<(i32, i64)>"])
        );
        assert_eq!(element("&Vec<Account>").as_deref(), Some("Account"));
        assert_eq!(element("&[u8]").as_deref(), Some("u8"));
        assert_eq!(
            part("((i32, bool), Vec<str>)", 0).as_deref(),
            Some("(i32, bool)")
        );
        assert_eq!(part("&(i32, str)", 1).as_deref(), Some("str"));
    }

    #[test]
    fn names_resolve_across_modules() {
        let root = PathBuf::from("/p/main.zr");
        let read = |path: &Path| match path.to_str()? {
            "/p/main.zr" => {
                Some("import geo;\nfn main() { var p = geo::Point { x: 1 }; p.x; p.len(); }".into())
            }
            "/p/geo.zr" => {
                Some("pub struct Point { x: i32, fn len(self) i32 { return self.x; } }".into())
            }
            _ => None,
        };
        let program = Program::load(std::slice::from_ref(&root), None, read);
        let main = program.find(&root).unwrap();
        let geo = program.find(Path::new("/p/geo.zr")).unwrap();
        let text = &program.files[main].text;
        let at = |needle: &str| text.rfind(needle).unwrap();
        assert_eq!(
            program.at(main, at("x;")).map(|(_, d)| d),
            Some(Def::Item(geo, 1))
        );
        assert_eq!(
            program.at(main, at("len")).map(|(_, d)| d),
            Some(Def::Item(geo, 2))
        );
        assert_eq!(
            program.at(main, at("geo::")).map(|(_, d)| d),
            Some(Def::Module(geo))
        );
        assert_eq!(program.occurrences(Def::Item(geo, 1)).len(), 4);
        assert_eq!(program.describe(Def::Local(main, 0)), "var p: geo::Point");
    }

    #[test]
    fn subfolder_modules_import_from_the_folder_above() {
        let root = PathBuf::from("/p/rivales/oro.zr");
        let read = |path: &Path| match path.to_str()? {
            "/p/rivales/oro.zr" => Some("import juego::{Juego};\nfn f(j: Juego) {}".into()),
            "/p/juego.zr" => Some("pub struct Juego { x: i32 }".into()),
            _ => None,
        };
        let program = Program::load(std::slice::from_ref(&root), None, read);
        let oro = program.find(&root).unwrap();
        let juego = program.find(Path::new("/p/juego.zr")).unwrap();
        let text = &program.files[oro].text;
        assert_eq!(
            program
                .at(oro, text.rfind("Juego)").unwrap())
                .map(|(_, d)| d),
            Some(Def::Item(juego, 0))
        );
    }

    const TYPED: &str = "enum Shape { Circle(f64), Rect(f64, f64) }
struct Point { x: i32, fn len(self) i32 { return self.x; } }
struct Map<K, V> { keys: Vec<K>, fn new() Map<K, V> {} fn get(self, key: K) (&V)? { return None; } fn put(var self, key: K, value: V) {} fn wider<U>(self, u: U) (K, U) {} }
fn pick<T>(items: Vec<T>) T {}
fn pair() (i32, (bool, u8)) { return (1, (true, 2)); }
fn swap<T>(twin: (T, T)) (T, T) {}
fn either<T>(lhs: T, rhs: T) T {}
fn takes(given_list: &Vec<i64>) {}
struct Wrap<T> { inner: T }
fn make_any<T>() T {}
fn apply(given_points: &Vec<Point>, each: fn(&Point) i32) i32 {}
fn make_point() Point {}
const ORIGIN = make_point();
struct Other { fn len(self) i32 { return 0; } }
fn find(points: &var Vec<Point>) Point? { return None; }
fn main() {
    var points: Vec<Point> = Vec.new();
    var a = &var points[0];
    var b = *a;
    var c = points.get(0).unwrap();
    var d = points.pop()?;
    var e = find(&var points)!;
    for p in &points { p.x; }
    for i in 0..3 { }
    var wides: Vec<i64> = Vec.new();
    for pushed in 0..3 { wides.push(pushed); }
    for k, item in points { }
    var m: Map<i64, Point> = make();
    var f = m.get(1);
    var g = m.get(1).copy();
    var built = Map.new<i64, Point>();
    var got = built.get(1);
    var popped = Vec.new<Point>().pop().unwrap();
    var picked = pick<Point>(points);
    var s = Shape::Rect(1.0, 2.0);
    match s { Shape::Rect(w, h) => {} default => {} }
    match find(&var points) { Some(q) => {} None => {} }
    var r: i32! = Ok(1);
    match r { Ok(v) => {} Err(code) => {} }
    var t: str = \"a\";
    var byte = t[0];
    var n = 0;
    var x = 1.5 * 2;
    var wide = points.len() as i64;
    var ok = n < 3 && true;
    var neg = -x;
    var txt = \"hi\";
    var ch = 'c';
    var sz = 2 * points.len();
    var part = txt[1..];
    var few = points[..1];
    var lit = Vec[1, 2];
    var table: HashMap<str, Point> = make();
    for (label, val) in table { }
    var u = unknown();
    u.len();
    u.x;
    a.x;
    var sl = points[..1];
    sl.len();
    var front = &var points[..1];
    front.sort();
    var nums: Vec<i64> = [1];
    var total = nums[..].sum();
    var (first, ((flag), _)) = pair();
    var nested: (f64, (bool, u8)) = (1.5, (true, 2));
    var inner = nested.1.0;
    var weights: Vec<(u8, f64)> = Vec.new();
    for (small, weight) in weights {}
    for (both, num) in zip(weights, nums) {}
    var sign = if 1 < 2 { -1 } else if 2 < 3 { 0 } else { 1 };
    for idx in 0..points.len() {}
    var low = i64.MAX;
    var raw = `raw`;
    var big = 1e5;
    var pair = (1, txt);
    var open = Vec.new();
    open.push((1, txt));
    var top = open.pop().unwrap();
    var later = Map.new();
    later.get(1);
    later.put(2, txt);
    var swapped = swap((txt, txt));
    var adopted = either(1 + 1, wide);
    var some = Some(txt);
    var maybe = if ok { None } else { n };
    var branch = if ok { 5 } else { byte };
    var window = &var nums[0..1];
    var copies = Vec[txt; 3];
    var xs = points.map(fn(p) p.x);
    var pairing = built.wider<u8>(1);
    var passed = Vec.new();
    takes(&passed);
    const unit: != Ok();
    var plus = 1 + byte;
    var matched = match n { 0 => None, default => n };
    var mask = (1 << n) - wide;
    var copied = a.copy();
    var refs: Vec<&Point> = make();
    var taken = refs.pop().unwrap();
    var arr = [1, 2, 3];
    var zeros = [0; 4];
    var wrapped = Wrap { inner: txt };
    var anything = make_any();
    var applied = apply(&points, fn(pt) pt.x);
    var from_const = ORIGIN;
}
";

    #[test]
    fn types_follow_what_the_source_writes() {
        let root = PathBuf::from("/p/main.zr");
        let read = |_: &Path| Some(TYPED.to_string());
        let program = Program::load(std::slice::from_ref(&root), None, read);
        let main = program.find(&root).unwrap();
        assert!(program.files[main].module.errors.is_empty());
        let locals = &program.files[main].module.locals;
        let shown = |name: &str| {
            let at = locals.iter().position(|l| l.name == name).unwrap();
            program.describe(Def::Local(main, at))
        };
        for (name, expected) in [
            ("a", "var a: &var Point"),
            ("b", "var b: Point"),
            ("c", "var c: &Point"),
            ("d", "var d: Point"),
            ("e", "var e: Point"),
            ("p", "p: Point"),
            ("i", "i: i32"),
            ("pushed", "pushed: i64"),
            ("k", "k: usize"),
            ("item", "item: Point"),
            ("f", "var f: (&Point)?"),
            ("g", "var g: Point?"),
            ("built", "var built: Map<i64, Point>"),
            ("got", "var got: (&Point)?"),
            ("popped", "var popped: Point"),
            ("picked", "var picked: Point"),
            ("h", "h: f64"),
            ("q", "q: Point"),
            ("v", "v: i32"),
            ("code", "code: i32"),
            ("byte", "var byte: u8"),
            ("n", "var n: i32"),
            ("x", "var x: f64"),
            ("wide", "var wide: i64"),
            ("ok", "var ok: bool"),
            ("neg", "var neg: f64"),
            ("txt", "var txt: str"),
            ("ch", "var ch: i32"),
            ("sz", "var sz: usize"),
            ("part", "var part: str"),
            ("few", "var few: &[Point]"),
            ("lit", "var lit: Vec<i32>"),
            ("label", "label: str"),
            ("val", "val: Point"),
            ("total", "var total: i64"),
            ("first", "first: i32"),
            ("flag", "flag: bool"),
            ("inner", "var inner: bool"),
            ("small", "small: u8"),
            ("weight", "weight: f64"),
            ("both", "both: (u8, f64)"),
            ("num", "num: i64"),
            ("sign", "var sign: i32"),
            ("idx", "idx: usize"),
            ("low", "var low: i64"),
            ("raw", "var raw: str"),
            ("big", "var big: f64"),
            ("pair", "var pair: (i32, str)"),
            ("open", "var open: Vec<(i32, str)>"),
            ("top", "var top: (i32, str)"),
            ("later", "var later: Map<i32, str>"),
            ("swapped", "var swapped: (str, str)"),
            ("adopted", "var adopted: i64"),
            ("some", "var some: str?"),
            ("maybe", "var maybe: i32?"),
            ("branch", "var branch: u8"),
            ("window", "var window: &var [i64]"),
            ("copies", "var copies: Vec<str>"),
            ("xs", "var xs: Vec<i32>"),
            ("pairing", "var pairing: (i64, u8)"),
            ("passed", "var passed: Vec<i64>"),
            ("s", "var s: Shape"),
            ("plus", "var plus: u8"),
            ("matched", "var matched: i32?"),
            ("mask", "var mask: i64"),
            ("copied", "var copied: Point"),
            ("taken", "var taken: &Point"),
            ("arr", "var arr: Array<i32, 3>"),
            ("zeros", "var zeros: Array<i32, 4>"),
            ("wrapped", "var wrapped: Wrap<str>"),
            ("anything", "var anything"),
            ("pt", "pt: &Point"),
            ("from_const", "var from_const: Point"),
        ] {
            assert_eq!(shown(name), expected);
        }
        let at = |needle: &str| TYPED.rfind(needle).unwrap() + 2;
        let meanings = |needle| {
            program
                .meanings(main, at(needle))
                .map(|(_, defs)| defs.len())
        };
        assert_eq!(meanings("u.len"), Some(2));
        assert_eq!(meanings("u.x"), Some(1));
        let labels = |needle| {
            let found = crate::complete::completion(&program, main, at(needle), true);
            found.into_iter().map(|item| item.label).collect::<Vec<_>>()
        };
        assert_eq!(labels("a.x"), ["x", "len"]);
        assert!(!labels("l.len").contains(&"sort".to_string()));
        assert!(labels("t.sort").contains(&"sort".to_string()));
        assert!(labels("u.x").is_empty());
    }
}
