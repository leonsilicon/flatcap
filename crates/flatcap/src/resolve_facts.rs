//! Everything the Rust resolution rules need from one `.rs` file, taken from its syn syntax tree:
//! the names each module declares, its imports and `mod` declarations, and the path roots it uses.

use crate::resolve_cfg::{self, Cfg, Env};
use proc_macro2::{Span, TokenStream, TokenTree};
use std::collections::HashSet;
use std::ops::Range;
use std::path::Path;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Attribute, Meta, Token};

#[derive(Debug, Default)]
pub struct Facts {
    pub parsed: bool,
    /// From the file's own `#![cfg(…)]`.
    pub cfg: Cfg,
    /// Scope 0 is the file's module; the rest are its inline modules.
    pub scopes: Vec<Scope>,
    pub rustc_private: bool,
    pub registered_tools: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Scope {
    pub names: Vec<Def>,
    pub globs: Vec<Glob>,
    pub imports: Vec<Import>,
    pub enums: Vec<(String, Vec<String>)>,
    /// Item-position macro invocations, which may declare anything.
    pub macro_calls: Vec<MacroCall>,
    pub macro_defs: Vec<MacroDef>,
    /// Identifiers inside each item that carries an attribute which may be an attribute macro.
    pub attributed: Vec<HashSet<String>>,
    pub extern_aliases: Vec<String>,
    pub mods: Vec<ModDecl>,
    pub refs: Vec<Ref>,
}

#[derive(Debug)]
pub struct Def {
    pub name: String,
    /// For a name brought in by `use`, the root of the path it came from: `use rex::{self}` does not
    /// make `rex` a local name, `use crate::rex` does.
    pub origin: Option<String>,
    /// `use crate::name;`, which declares `name` only if the crate root already has it.
    pub from_root_itself: bool,
    pub public: bool,
}

#[derive(Debug)]
pub struct Glob {
    pub path: Vec<String>,
    pub leading: bool,
    pub public: bool,
}

#[derive(Debug)]
pub struct Import {
    pub name: String,
    pub path: Vec<String>,
    pub leading: bool,
}

#[derive(Debug)]
pub struct MacroCall {
    pub name: String,
    pub idents: HashSet<String>,
}

#[derive(Debug)]
pub struct MacroDef {
    pub name: String,
    pub idents: HashSet<String>,
    pub exported: bool,
}

#[derive(Debug)]
pub struct ModDecl {
    pub name: String,
    pub cfg: Cfg,
    /// `#[path = "…"]`.
    pub path: Option<String>,
    /// Paths from `#[cfg_attr(…, path = "…")]`.
    pub conditional_paths: Vec<String>,
    /// The scope of an inline `mod x { … }`; `None` for `mod x;`.
    pub body: Option<usize>,
    pub span: Range<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    /// `name::…`, `use name`, `extern crate name`: `name` may be an external crate.
    Root,
    /// `crate::name`: `name` must be declared at the crate root.
    CratePath,
}

#[derive(Debug)]
pub struct Ref {
    pub kind: RefKind,
    pub name: String,
    /// `::name::…` or `extern crate name`: only the extern prelude can supply it.
    pub external: bool,
    pub cfg: Cfg,
    pub span: Range<usize>,
}

fn ident_name(ident: &syn::Ident) -> String {
    let name = ident.to_string();
    name.strip_prefix("r#").map(str::to_owned).unwrap_or(name)
}

fn range(span: Span) -> Range<usize> {
    span.byte_range()
}

fn collect_idents(tokens: TokenStream, out: &mut HashSet<String>) {
    for token in tokens {
        match token {
            TokenTree::Ident(ident) => {
                out.insert(ident_name(&ident));
            }
            TokenTree::Group(group) => collect_idents(group.stream(), out),
            _ => {}
        }
    }
}

/// Attributes built into rustc (or tools) that never expand into new items.
const INERT_ATTRS: [&str; 38] = [
    "cfg",
    "cfg_attr",
    "allow",
    "warn",
    "deny",
    "forbid",
    "expect",
    "doc",
    "inline",
    "cold",
    "must_use",
    "deprecated",
    "repr",
    "test",
    "bench",
    "ignore",
    "should_panic",
    "no_mangle",
    "export_name",
    "link",
    "link_name",
    "link_section",
    "used",
    "path",
    "macro_use",
    "macro_export",
    "non_exhaustive",
    "automatically_derived",
    "track_caller",
    "target_feature",
    "unsafe",
    "global_allocator",
    "panic_handler",
    "proc_macro",
    "proc_macro_derive",
    "proc_macro_attribute",
    "default",
    "no_implicit_prelude",
];

const TOOL_NAMESPACES: [&str; 8] = [
    "rustfmt",
    "clippy",
    "diagnostic",
    "miri",
    "rust_analyzer",
    "rustdoc",
    "rustc",
    "coverage",
];

fn may_expand(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        let path = attr.path();
        match path.get_ident() {
            Some(ident) => !INERT_ATTRS.contains(&ident_name(ident).as_str()),
            None => path
                .segments
                .first()
                .is_none_or(|s| !TOOL_NAMESPACES.contains(&ident_name(&s.ident).as_str())),
        }
    })
}

fn item_attrs(item: &syn::Item) -> &[Attribute] {
    use syn::Item::*;
    match item {
        Const(i) => &i.attrs,
        Enum(i) => &i.attrs,
        ExternCrate(i) => &i.attrs,
        Fn(i) => &i.attrs,
        ForeignMod(i) => &i.attrs,
        Impl(i) => &i.attrs,
        Macro(i) => &i.attrs,
        Mod(i) => &i.attrs,
        Static(i) => &i.attrs,
        Struct(i) => &i.attrs,
        Trait(i) => &i.attrs,
        TraitAlias(i) => &i.attrs,
        Type(i) => &i.attrs,
        Union(i) => &i.attrs,
        Use(i) => &i.attrs,
        _ => &[],
    }
}

fn is_public(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Public(_))
}

/// One leaf of a `use` tree: `a::b as c` or `a::b::*`.
struct UseLeaf {
    path: Vec<String>,
    /// The name the leaf introduces; `None` for a glob.
    name: Option<String>,
    /// Span of the first and second path segment.
    spans: [Option<Range<usize>>; 2],
}

fn use_leaves(
    tree: &syn::UseTree,
    path: &mut Vec<String>,
    spans: &mut Vec<Range<usize>>,
    out: &mut Vec<UseLeaf>,
) {
    let leaf = |path: &[String], spans: &[Range<usize>], name: Option<String>| UseLeaf {
        path: path.to_vec(),
        name,
        spans: [spans.first().cloned(), spans.get(1).cloned()],
    };
    match tree {
        syn::UseTree::Path(p) => {
            path.push(ident_name(&p.ident));
            spans.push(range(p.ident.span()));
            use_leaves(&p.tree, path, spans, out);
            path.pop();
            spans.pop();
        }
        syn::UseTree::Name(n) => {
            let name = ident_name(&n.ident);
            if name == "self" {
                out.push(leaf(path, spans, path.last().cloned()));
            } else {
                path.push(name.clone());
                spans.push(range(n.ident.span()));
                out.push(leaf(path, spans, Some(name)));
                path.pop();
                spans.pop();
            }
        }
        syn::UseTree::Rename(r) => {
            let source = ident_name(&r.ident);
            let alias = Some(ident_name(&r.rename));
            if source == "self" {
                out.push(leaf(path, spans, alias));
            } else {
                path.push(source);
                spans.push(range(r.ident.span()));
                out.push(leaf(path, spans, alias));
                path.pop();
                spans.pop();
            }
        }
        syn::UseTree::Glob(_) => out.push(leaf(path, spans, None)),
        syn::UseTree::Group(g) => {
            for item in &g.items {
                use_leaves(item, path, spans, out);
            }
        }
    }
}

fn leaves_of(item: &syn::ItemUse) -> Vec<UseLeaf> {
    let mut out = Vec::new();
    use_leaves(&item.tree, &mut Vec::new(), &mut Vec::new(), &mut out);
    out
}

/// Names a block or generic parameter list makes local, which hide a crate of the same name.
#[derive(Default)]
struct Frame {
    names: Vec<Def>,
    /// The block has a glob import, so any name may be local.
    open: bool,
}

impl Frame {
    fn shadows(&self, name: &str) -> bool {
        self.open
            || self
                .names
                .iter()
                .any(|d| d.name == name && d.origin.as_deref() != Some(name))
    }

    fn add(&mut self, name: String) {
        self.names.push(Def {
            name,
            origin: None,
            from_root_itself: false,
            public: false,
        });
    }
}

/// Every identifier a pattern binds, anywhere inside a function or initializer.
#[derive(Default)]
struct Bindings(Frame);

impl<'ast> Visit<'ast> for Bindings {
    fn visit_pat_ident(&mut self, node: &'ast syn::PatIdent) {
        self.0.add(ident_name(&node.ident));
        visit::visit_pat_ident(self, node);
    }
    fn visit_item(&mut self, _: &'ast syn::Item) {}
}

struct Extractor<'a> {
    env: Env<'a>,
    facts: Facts,
    scope: usize,
    cfg: Cfg,
    frames: Vec<Frame>,
}

/// Declares what `item` adds to its module or block.
fn declared(item: &syn::Item, out: &mut Vec<Def>) {
    let mut add = |ident: &syn::Ident, vis: &syn::Visibility| {
        out.push(Def {
            name: ident_name(ident),
            origin: None,
            from_root_itself: false,
            public: is_public(vis),
        })
    };
    use syn::Item::*;
    match item {
        Const(i) => add(&i.ident, &i.vis),
        Enum(i) => add(&i.ident, &i.vis),
        Fn(i) => add(&i.sig.ident, &i.vis),
        Mod(i) => add(&i.ident, &i.vis),
        Static(i) => add(&i.ident, &i.vis),
        Struct(i) => add(&i.ident, &i.vis),
        Trait(i) => add(&i.ident, &i.vis),
        TraitAlias(i) => add(&i.ident, &i.vis),
        Type(i) => add(&i.ident, &i.vis),
        Union(i) => add(&i.ident, &i.vis),
        ExternCrate(i) => {
            let source = ident_name(&i.ident);
            let name = i
                .rename
                .as_ref()
                .map(|(_, alias)| ident_name(alias))
                .unwrap_or_else(|| source.clone());
            out.push(Def {
                name,
                origin: Some(source),
                from_root_itself: false,
                public: is_public(&i.vis),
            });
        }
        ForeignMod(i) => {
            for foreign in &i.items {
                match foreign {
                    syn::ForeignItem::Fn(f) => add(&f.sig.ident, &f.vis),
                    syn::ForeignItem::Static(f) => add(&f.ident, &f.vis),
                    syn::ForeignItem::Type(f) => add(&f.ident, &f.vis),
                    _ => {}
                }
            }
        }
        Macro(i) => {
            if let Some(ident) = &i.ident {
                out.push(Def {
                    name: ident_name(ident),
                    origin: None,
                    from_root_itself: false,
                    public: false,
                });
            }
        }
        Use(i) => {
            for leaf in leaves_of(i) {
                let Some(name) = leaf.name else { continue };
                if name == "_" {
                    continue;
                }
                out.push(Def {
                    from_root_itself: leaf.path.len() == 2
                        && leaf.path[0] == "crate"
                        && leaf.path[1] == name,
                    name,
                    origin: if i.leading_colon.is_some() {
                        leaf.path.first().cloned()
                    } else {
                        leaf.path.first().filter(|root| *root != "self").cloned()
                    },
                    public: is_public(&i.vis),
                });
            }
        }
        _ => {}
    }
}

impl Extractor<'_> {
    fn shadowed(&self, name: &str) -> bool {
        self.frames.iter().any(|f| f.shadows(name))
    }

    fn push_ref(&mut self, kind: RefKind, name: String, external: bool, span: Range<usize>) {
        if self.cfg == Cfg::Dead {
            return;
        }
        if kind == RefKind::Root && !external && self.shadowed(&name) {
            return;
        }
        self.facts.scopes[self.scope].refs.push(Ref {
            kind,
            name,
            external,
            cfg: self.cfg,
            span,
        });
    }

    fn record_path(&mut self, path: &syn::Path) {
        if path.segments.len() < 2 {
            return;
        }
        let first = &path.segments[0].ident;
        let name = ident_name(first);
        if path.leading_colon.is_some() {
            self.push_ref(RefKind::Root, name, true, range(first.span()));
        } else if name == "crate" {
            let second = &path.segments[1].ident;
            self.push_ref(
                RefKind::CratePath,
                ident_name(second),
                false,
                range(second.span()),
            );
        } else {
            self.push_ref(RefKind::Root, name, false, range(first.span()));
        }
    }

    /// Runs `body` under `attrs`' cfg, or not at all when they compile the node out.
    fn under(&mut self, attrs: &[Attribute], body: impl FnOnce(&mut Self)) {
        let outer = self.cfg;
        self.cfg = outer.and(resolve_cfg::of_attrs(attrs, self.env));
        if self.cfg != Cfg::Dead {
            body(self);
        }
        self.cfg = outer;
    }

    fn with_frame(&mut self, frame: Frame, body: impl FnOnce(&mut Self)) {
        self.frames.push(frame);
        body(self);
        self.frames.pop();
    }

    fn generics_frame(generics: &syn::Generics) -> Frame {
        let mut frame = Frame::default();
        for param in &generics.params {
            match param {
                syn::GenericParam::Type(t) => frame.add(ident_name(&t.ident)),
                syn::GenericParam::Const(c) => frame.add(ident_name(&c.ident)),
                syn::GenericParam::Lifetime(_) => {}
            }
        }
        frame
    }

    fn fn_frame(sig: &syn::Signature, block: Option<&syn::Block>) -> Frame {
        let mut bindings = Bindings(Self::generics_frame(&sig.generics));
        bindings.visit_signature(sig);
        if let Some(block) = block {
            bindings.visit_block(block);
        }
        bindings.0
    }

    fn attribute_path(&mut self, meta: &Meta) {
        let path = meta.path();
        if path.is_ident("derive") {
            if let Meta::List(list) = meta {
                if let Ok(paths) =
                    list.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
                {
                    for derive in &paths {
                        self.record_path(derive);
                    }
                }
            }
        } else if path.is_ident("cfg_attr") {
            let Meta::List(list) = meta else { return };
            let Ok(items) = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            else {
                return;
            };
            let mut items = items.into_iter();
            let Some(predicate) = items.next() else {
                return;
            };
            let outer = self.cfg;
            self.cfg = outer.and(resolve_cfg::of_predicate(&predicate, self.env));
            for nested in items {
                self.attribute_path(&nested);
            }
            self.cfg = outer;
        } else if path.segments.len() >= 2 {
            let first = ident_name(&path.segments[0].ident);
            if !TOOL_NAMESPACES.contains(&first.as_str())
                && !self.facts.registered_tools.contains(&first)
            {
                self.record_path(path);
            }
        }
    }

    fn module_items(&mut self, items: &[syn::Item]) {
        for item in items {
            let attrs = item_attrs(item);
            let cfg = resolve_cfg::of_attrs(attrs, self.env);
            let scope = self.scope;
            let mut names = Vec::new();
            declared(item, &mut names);
            self.facts.scopes[scope].names.append(&mut names);
            if may_expand(attrs) {
                let mut idents = HashSet::new();
                collect_idents(quote::ToTokens::to_token_stream(item), &mut idents);
                self.facts.scopes[scope].attributed.push(idents);
            }
            match item {
                syn::Item::Use(u) => {
                    for leaf in leaves_of(u) {
                        let leading = u.leading_colon.is_some();
                        match leaf.name {
                            Some(name) => self.facts.scopes[scope].imports.push(Import {
                                name,
                                path: leaf.path,
                                leading,
                            }),
                            None => self.facts.scopes[scope].globs.push(Glob {
                                path: leaf.path,
                                leading,
                                public: is_public(&u.vis),
                            }),
                        }
                    }
                }
                syn::Item::Enum(e) => self.facts.scopes[scope].enums.push((
                    ident_name(&e.ident),
                    e.variants.iter().map(|v| ident_name(&v.ident)).collect(),
                )),
                syn::Item::ExternCrate(e) => {
                    let alias = e
                        .rename
                        .as_ref()
                        .map(|(_, alias)| ident_name(alias))
                        .unwrap_or_else(|| ident_name(&e.ident));
                    self.facts.scopes[scope].extern_aliases.push(alias);
                }
                syn::Item::Macro(m) => {
                    let mut idents = HashSet::new();
                    collect_idents(m.mac.tokens.clone(), &mut idents);
                    match &m.ident {
                        Some(ident) => self.facts.scopes[scope].macro_defs.push(MacroDef {
                            name: ident_name(ident),
                            idents,
                            exported: m.attrs.iter().any(|a| a.path().is_ident("macro_export")),
                        }),
                        None => self.facts.scopes[scope].macro_calls.push(MacroCall {
                            name: m
                                .mac
                                .path
                                .segments
                                .last()
                                .map(|s| ident_name(&s.ident))
                                .unwrap_or_default(),
                            idents,
                        }),
                    }
                }
                _ => {}
            }
            if let syn::Item::Mod(m) = item {
                let body = m.content.as_ref().map(|_| {
                    self.facts.scopes.push(Scope::default());
                    self.facts.scopes.len() - 1
                });
                let mut path = None;
                let mut conditional_paths = Vec::new();
                for attr in &m.attrs {
                    if attr.path().is_ident("path") {
                        path = string_value(&attr.meta);
                    } else if attr.path().is_ident("cfg_attr") {
                        if let Ok(items) =
                            attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                        {
                            conditional_paths.extend(
                                items
                                    .iter()
                                    .skip(1)
                                    .filter(|meta| meta.path().is_ident("path"))
                                    .filter_map(string_value),
                            );
                        }
                    }
                }
                let inner = m
                    .content
                    .as_ref()
                    .map(|_| resolve_cfg::of_attrs(&m.attrs, self.env))
                    .unwrap_or_default();
                self.facts.scopes[scope].mods.push(ModDecl {
                    name: ident_name(&m.ident),
                    cfg: cfg.and(inner),
                    path,
                    conditional_paths,
                    body,
                    span: range(m.ident.span()),
                });
                let outer_cfg = self.cfg;
                self.cfg = outer_cfg.and(cfg);
                for attr in m
                    .attrs
                    .iter()
                    .filter(|a| matches!(a.style, syn::AttrStyle::Outer))
                {
                    self.visit_attribute(attr);
                }
                if let (Some(index), Some((_, content))) = (body, &m.content) {
                    // A scope's refs are relative to the scope; its own cfg is on the ModDecl.
                    self.cfg = if cfg == Cfg::Dead {
                        Cfg::Dead
                    } else {
                        Cfg::Live
                    };
                    let frames = std::mem::take(&mut self.frames);
                    self.scope = index;
                    self.module_items(content);
                    self.scope = scope;
                    self.frames = frames;
                }
                self.cfg = outer_cfg;
            } else {
                self.visit_item(item);
            }
        }
    }
}

fn string_value(meta: &Meta) -> Option<String> {
    let Meta::NameValue(pair) = meta else {
        return None;
    };
    match &pair.value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(s),
            ..
        }) => Some(s.value()),
        _ => None,
    }
}

impl<'ast> Visit<'ast> for Extractor<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        self.under(item_attrs(item), |this| match item {
            // Items declared inside a block are already in its frame; their modules are not followed.
            syn::Item::Mod(_) => {}
            syn::Item::Macro(m) => {
                if m.ident.is_none() {
                    this.visit_item_macro(m);
                }
            }
            syn::Item::Fn(f) => this.with_frame(Extractor::fn_frame(&f.sig, Some(&f.block)), |t| {
                visit::visit_item_fn(t, f)
            }),
            syn::Item::Impl(i) => this.with_frame(Extractor::generics_frame(&i.generics), |t| {
                visit::visit_item_impl(t, i)
            }),
            syn::Item::Trait(i) => this.with_frame(Extractor::generics_frame(&i.generics), |t| {
                visit::visit_item_trait(t, i)
            }),
            syn::Item::TraitAlias(i) => this
                .with_frame(Extractor::generics_frame(&i.generics), |t| {
                    visit::visit_item_trait_alias(t, i)
                }),
            syn::Item::Struct(i) => this.with_frame(Extractor::generics_frame(&i.generics), |t| {
                visit::visit_item_struct(t, i)
            }),
            syn::Item::Enum(i) => this.with_frame(Extractor::generics_frame(&i.generics), |t| {
                visit::visit_item_enum(t, i)
            }),
            syn::Item::Union(i) => this.with_frame(Extractor::generics_frame(&i.generics), |t| {
                visit::visit_item_union(t, i)
            }),
            syn::Item::Type(i) => this.with_frame(Extractor::generics_frame(&i.generics), |t| {
                visit::visit_item_type(t, i)
            }),
            syn::Item::Const(i) => {
                let mut bindings = Bindings::default();
                bindings.visit_expr(&i.expr);
                this.with_frame(bindings.0, |t| visit::visit_item_const(t, i))
            }
            syn::Item::Static(i) => {
                let mut bindings = Bindings::default();
                bindings.visit_expr(&i.expr);
                this.with_frame(bindings.0, |t| visit::visit_item_static(t, i))
            }
            other => visit::visit_item(this, other),
        });
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        for attr in &item.attrs {
            self.visit_attribute(attr);
        }
        let leading = item.leading_colon.is_some();
        for leaf in leaves_of(item) {
            let (Some(root), Some(span)) = (leaf.path.first(), leaf.spans[0].clone()) else {
                continue;
            };
            if root == "crate" && !leading {
                if let (Some(second), Some(span)) = (leaf.path.get(1), leaf.spans[1].clone()) {
                    self.push_ref(RefKind::CratePath, second.clone(), false, span);
                }
            } else if leaf.path.len() >= 2 || leaf.name.is_some() {
                self.push_ref(RefKind::Root, root.clone(), leading, span);
            }
        }
    }

    fn visit_item_extern_crate(&mut self, item: &'ast syn::ItemExternCrate) {
        for attr in &item.attrs {
            self.visit_attribute(attr);
        }
        self.push_ref(
            RefKind::Root,
            ident_name(&item.ident),
            true,
            range(item.ident.span()),
        );
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        let mut frame = Frame::default();
        for stmt in &block.stmts {
            match stmt {
                syn::Stmt::Item(item) => {
                    declared(item, &mut frame.names);
                    match item {
                        syn::Item::Use(u) if leaves_of(u).iter().any(|l| l.name.is_none()) => {
                            frame.open = true;
                        }
                        syn::Item::Macro(m) if m.ident.is_none() => {
                            let mut idents = HashSet::new();
                            collect_idents(m.mac.tokens.clone(), &mut idents);
                            for name in idents {
                                frame.add(name);
                            }
                        }
                        _ => {}
                    }
                }
                // A braced macro in statement position may declare items.
                syn::Stmt::Macro(m) if matches!(m.mac.delimiter, syn::MacroDelimiter::Brace(_)) => {
                    let mut idents = HashSet::new();
                    collect_idents(m.mac.tokens.clone(), &mut idents);
                    for name in idents {
                        frame.add(name);
                    }
                }
                _ => {}
            }
        }
        self.with_frame(frame, |t| visit::visit_block(t, block));
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        match item {
            syn::ImplItem::Fn(f) => self.under(&f.attrs, |t| {
                t.with_frame(Extractor::fn_frame(&f.sig, Some(&f.block)), |t| {
                    visit::visit_impl_item_fn(t, f)
                })
            }),
            syn::ImplItem::Const(c) => self.under(&c.attrs, |t| {
                let mut bindings = Bindings(Extractor::generics_frame(&c.generics));
                bindings.visit_expr(&c.expr);
                t.with_frame(bindings.0, |t| visit::visit_impl_item_const(t, c))
            }),
            syn::ImplItem::Type(i) => self.under(&i.attrs, |t| {
                t.with_frame(Extractor::generics_frame(&i.generics), |t| {
                    visit::visit_impl_item_type(t, i)
                })
            }),
            syn::ImplItem::Macro(m) => self.under(&m.attrs, |t| visit::visit_impl_item_macro(t, m)),
            other => visit::visit_impl_item(self, other),
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        match item {
            syn::TraitItem::Fn(f) => self.under(&f.attrs, |t| {
                t.with_frame(Extractor::fn_frame(&f.sig, f.default.as_ref()), |t| {
                    visit::visit_trait_item_fn(t, f)
                })
            }),
            syn::TraitItem::Const(c) => {
                self.under(&c.attrs, |t| visit::visit_trait_item_const(t, c))
            }
            syn::TraitItem::Type(i) => self.under(&i.attrs, |t| {
                t.with_frame(Extractor::generics_frame(&i.generics), |t| {
                    visit::visit_trait_item_type(t, i)
                })
            }),
            syn::TraitItem::Macro(m) => {
                self.under(&m.attrs, |t| visit::visit_trait_item_macro(t, m))
            }
            other => visit::visit_trait_item(self, other),
        }
    }

    fn visit_foreign_item(&mut self, item: &'ast syn::ForeignItem) {
        let attrs: &[Attribute] = match item {
            syn::ForeignItem::Fn(i) => &i.attrs,
            syn::ForeignItem::Static(i) => &i.attrs,
            syn::ForeignItem::Type(i) => &i.attrs,
            syn::ForeignItem::Macro(i) => &i.attrs,
            _ => &[],
        };
        self.under(attrs, |t| match item {
            syn::ForeignItem::Fn(f) => t.with_frame(Extractor::fn_frame(&f.sig, None), |t| {
                visit::visit_foreign_item_fn(t, f)
            }),
            other => visit::visit_foreign_item(t, other),
        });
    }

    fn visit_local(&mut self, node: &'ast syn::Local) {
        self.under(&node.attrs, |t| visit::visit_local(t, node));
    }

    fn visit_stmt_macro(&mut self, node: &'ast syn::StmtMacro) {
        self.under(&node.attrs, |t| visit::visit_stmt_macro(t, node));
    }

    fn visit_expr(&mut self, node: &'ast syn::Expr) {
        let attrs: &[Attribute] = match node {
            syn::Expr::Array(e) => &e.attrs,
            syn::Expr::Assign(e) => &e.attrs,
            syn::Expr::Async(e) => &e.attrs,
            syn::Expr::Await(e) => &e.attrs,
            syn::Expr::Binary(e) => &e.attrs,
            syn::Expr::Block(e) => &e.attrs,
            syn::Expr::Call(e) => &e.attrs,
            syn::Expr::Closure(e) => &e.attrs,
            syn::Expr::Const(e) => &e.attrs,
            syn::Expr::ForLoop(e) => &e.attrs,
            syn::Expr::If(e) => &e.attrs,
            syn::Expr::Loop(e) => &e.attrs,
            syn::Expr::Macro(e) => &e.attrs,
            syn::Expr::Match(e) => &e.attrs,
            syn::Expr::MethodCall(e) => &e.attrs,
            syn::Expr::Path(e) => &e.attrs,
            syn::Expr::Return(e) => &e.attrs,
            syn::Expr::Struct(e) => &e.attrs,
            syn::Expr::Tuple(e) => &e.attrs,
            syn::Expr::Unsafe(e) => &e.attrs,
            syn::Expr::While(e) => &e.attrs,
            _ => &[],
        };
        self.under(attrs, |t| visit::visit_expr(t, node));
    }

    fn visit_arm(&mut self, node: &'ast syn::Arm) {
        self.under(&node.attrs, |t| visit::visit_arm(t, node));
    }

    fn visit_field(&mut self, node: &'ast syn::Field) {
        self.under(&node.attrs, |t| visit::visit_field(t, node));
    }

    fn visit_field_value(&mut self, node: &'ast syn::FieldValue) {
        self.under(&node.attrs, |t| visit::visit_field_value(t, node));
    }

    fn visit_field_pat(&mut self, node: &'ast syn::FieldPat) {
        self.under(&node.attrs, |t| visit::visit_field_pat(t, node));
    }

    fn visit_variant(&mut self, node: &'ast syn::Variant) {
        self.under(&node.attrs, |t| visit::visit_variant(t, node));
    }

    fn visit_pat_type(&mut self, node: &'ast syn::PatType) {
        self.under(&node.attrs, |t| visit::visit_pat_type(t, node));
    }

    fn visit_receiver(&mut self, node: &'ast syn::Receiver) {
        self.under(&node.attrs, |t| visit::visit_receiver(t, node));
    }

    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        self.attribute_path(&attr.meta);
    }

    // `pub(in a::b)` is resolved by rules of its own.
    fn visit_vis_restricted(&mut self, _: &'ast syn::VisRestricted) {}

    // A path after `<T>::` names associated items; after `<T as a::Trait>` it starts with the trait.
    fn visit_expr_path(&mut self, node: &'ast syn::ExprPath) {
        match &node.qself {
            Some(q) if q.position == 0 => {
                self.visit_type(&q.ty);
                for segment in &node.path.segments {
                    self.visit_path_arguments(&segment.arguments);
                }
            }
            _ => visit::visit_expr_path(self, node),
        }
    }

    fn visit_type_path(&mut self, node: &'ast syn::TypePath) {
        match &node.qself {
            Some(q) if q.position == 0 => {
                self.visit_type(&q.ty);
                for segment in &node.path.segments {
                    self.visit_path_arguments(&segment.arguments);
                }
            }
            _ => visit::visit_type_path(self, node),
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        self.record_path(path);
        visit::visit_path(self, path);
    }
}

/// Parses one file. A file syn cannot parse comes back with `parsed: false`, which silences every
/// finding that would depend on what it declares.
pub fn extract(file: &Path, env: Env) -> Facts {
    let failed = Facts {
        parsed: false,
        scopes: vec![Scope::default()],
        ..Facts::default()
    };
    let Ok(mut text) = std::fs::read_to_string(file) else {
        return failed;
    };
    // Keep byte offsets equal to the file's: blank a BOM and a shebang line instead of removing them.
    if text.starts_with('\u{feff}') {
        text.replace_range(..3, "   ");
    }
    let after_bom = text.len() - text.trim_start_matches(' ').len();
    if text[after_bom..].starts_with("#!") && !text[after_bom + 2..].trim_start().starts_with('[') {
        let end = text.find('\n').unwrap_or(text.len());
        let blank = " ".repeat(end);
        text.replace_range(..end, &blank);
    }
    let facts = match syn::parse_str::<syn::File>(&text) {
        Ok(ast) => {
            let mut extractor = Extractor {
                env,
                facts: Facts {
                    parsed: true,
                    scopes: vec![Scope::default()],
                    ..Facts::default()
                },
                scope: 0,
                cfg: Cfg::Live,
                frames: Vec::new(),
            };
            for attr in &ast.attrs {
                if let Meta::List(list) = &attr.meta {
                    let mut idents = HashSet::new();
                    collect_idents(list.tokens.clone(), &mut idents);
                    if list.path.is_ident("feature") && idents.contains("rustc_private") {
                        extractor.facts.rustc_private = true;
                    }
                    if list.path.is_ident("register_tool") {
                        extractor.facts.registered_tools.extend(idents);
                    }
                }
            }
            extractor.facts.cfg = resolve_cfg::of_attrs(&ast.attrs, env);
            if extractor.facts.cfg != Cfg::Dead {
                for attr in &ast.attrs {
                    extractor.visit_attribute(attr);
                }
            }
            extractor.module_items(&ast.items);
            extractor.facts
        }
        Err(_) => failed,
    };
    proc_macro2::extra::invalidate_current_thread_spans();
    facts
}
