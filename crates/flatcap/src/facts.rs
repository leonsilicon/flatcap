//! What the rules need from a file's syntax tree: module specifiers, export nodes and the top-level
//! statements.

use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{walk, Visit};
use oxc_parser::{ParseOptions, Parser};
use oxc_span::{GetSpan, SourceType};
use std::path::Path;

#[derive(Debug, Clone, Copy)]
pub struct Spec<'a> {
    pub value: &'a str,
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StmtKind {
    ExportAll,
    ExportNamed,
    Other,
}

#[derive(Debug, Clone)]
pub struct TopStatement<'a> {
    pub kind: StmtKind,
    pub start: u32,
    pub end: u32,
    pub source: Option<Spec<'a>>,
    pub has_declaration: bool,
    /// `export {}`: the TypeScript module marker, not a public API.
    pub module_marker: bool,
    /// `export {} from "x"`: loads `x` (its types, for `export type {}`) and exports no name.
    pub exports_nothing: bool,
}

#[derive(Debug, Clone)]
pub struct ExportNode {
    pub start: u32,
    pub end: u32,
    /// `export {}`: the TypeScript module marker, not a public API.
    pub module_marker: bool,
}

/// A top-level export that only names a binding: `export { x }`, `export default x`,
/// `export const y = x.z`, `export type Y = X`.
#[derive(Debug, Clone)]
pub struct NamedExport<'a> {
    pub name: &'a str,
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Default)]
pub struct Facts<'a> {
    /// Each top-level import binding and its module specifier.
    pub imported: Vec<(&'a str, &'a str)>,
    pub named_exports: Vec<NamedExport<'a>>,
    pub program_start: u32,
    pub program_end: u32,
    pub specifiers: Vec<Spec<'a>>,
    pub exports: Vec<ExportNode>,
    pub statements: Vec<TopStatement<'a>>,
    pub suppressions: crate::directives::Suppressions,
}

struct Collector<'a> {
    specifiers: Vec<Spec<'a>>,
    exports: Vec<ExportNode>,
}

fn string_spec<'a>(literal: &StringLiteral<'a>) -> Spec<'a> {
    Spec {
        value: literal.value.as_str(),
        start: literal.span.start,
        end: literal.span.end,
    }
}

fn expression_spec<'a>(expression: &Expression<'a>) -> Option<Spec<'a>> {
    match expression {
        Expression::StringLiteral(literal) => Some(string_spec(literal)),
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => {
            let cooked = template.quasis.first()?.value.cooked.as_ref()?;
            Some(Spec {
                value: cooked.as_str(),
                start: template.span.start,
                end: template.span.end,
            })
        }
        _ => None,
    }
}

impl<'a> Visit<'a> for Collector<'a> {
    fn visit_import_declaration(&mut self, it: &ImportDeclaration<'a>) {
        self.specifiers.push(string_spec(&it.source));
        walk::walk_import_declaration(self, it);
    }

    fn visit_export_named_declaration(&mut self, it: &ExportNamedDeclaration<'a>) {
        if let Some(source) = &it.source {
            self.specifiers.push(string_spec(source));
        }
        self.exports.push(ExportNode {
            start: it.span.start,
            end: it.span.end,
            module_marker: it.declaration.is_none()
                && it.source.is_none()
                && it.specifiers.is_empty(),
        });
        walk::walk_export_named_declaration(self, it);
    }

    fn visit_export_all_declaration(&mut self, it: &ExportAllDeclaration<'a>) {
        self.specifiers.push(string_spec(&it.source));
        self.exports.push(ExportNode {
            start: it.span.start,
            end: it.span.end,
            module_marker: false,
        });
        walk::walk_export_all_declaration(self, it);
    }

    fn visit_export_default_declaration(&mut self, it: &ExportDefaultDeclaration<'a>) {
        self.exports.push(ExportNode {
            start: it.span.start,
            end: it.span.end,
            module_marker: false,
        });
        walk::walk_export_default_declaration(self, it);
    }

    fn visit_ts_export_assignment(&mut self, it: &TSExportAssignment<'a>) {
        self.exports.push(ExportNode {
            start: it.span.start,
            end: it.span.end,
            module_marker: false,
        });
        walk::walk_ts_export_assignment(self, it);
    }

    fn visit_import_expression(&mut self, it: &ImportExpression<'a>) {
        if let Some(spec) = expression_spec(&it.source) {
            self.specifiers.push(spec);
        }
        walk::walk_import_expression(self, it);
    }

    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        let is_require = match &it.callee {
            Expression::Identifier(id) => id.name == "require",
            callee => match callee.as_member_expression() {
                Some(member) => {
                    let object_is_require = matches!(member.object(), Expression::Identifier(id) if id.name == "require");
                    let property_is_resolve = match member {
                        MemberExpression::StaticMemberExpression(m) => m.property.name == "resolve",
                        MemberExpression::ComputedMemberExpression(m) => {
                            matches!(&m.expression, Expression::Identifier(id) if id.name == "resolve")
                        }
                        MemberExpression::PrivateFieldExpression(m) => m.field.name == "resolve",
                    };
                    object_is_require && property_is_resolve
                }
                None => false,
            },
        };
        if is_require {
            if let Some(first) = it.arguments.first().and_then(|a| a.as_expression()) {
                if let Some(spec) = expression_spec(first) {
                    self.specifiers.push(spec);
                }
            }
        }
        walk::walk_call_expression(self, it);
    }

    fn visit_ts_import_type(&mut self, it: &TSImportType<'a>) {
        self.specifiers.push(string_spec(&it.source));
        walk::walk_ts_import_type(self, it);
    }

    fn visit_ts_external_module_reference(&mut self, it: &TSExternalModuleReference<'a>) {
        self.specifiers.push(string_spec(&it.expression));
        walk::walk_ts_external_module_reference(self, it);
    }
}

fn top_statement<'a>(statement: &Statement<'a>) -> TopStatement<'a> {
    let span = statement.span();
    match statement {
        Statement::ExportAllDeclaration(d) => TopStatement {
            kind: StmtKind::ExportAll,
            start: span.start,
            end: span.end,
            source: Some(string_spec(&d.source)),
            has_declaration: false,
            module_marker: false,
            exports_nothing: false,
        },
        Statement::ExportNamedDeclaration(d) => TopStatement {
            kind: StmtKind::ExportNamed,
            start: span.start,
            end: span.end,
            source: d.source.as_ref().map(|source| string_spec(source)),
            has_declaration: d.declaration.is_some(),
            module_marker: d.declaration.is_none() && d.source.is_none() && d.specifiers.is_empty(),
            exports_nothing: d.declaration.is_none() && d.specifiers.is_empty(),
        },
        _ => TopStatement {
            kind: StmtKind::Other,
            start: span.start,
            end: span.end,
            source: None,
            has_declaration: false,
            module_marker: false,
            exports_nothing: false,
        },
    }
}

/// The identifier a value expression only names: `x` or `x.y.z`.
fn expression_root<'a>(expression: &Expression<'a>) -> Option<&'a str> {
    match expression {
        Expression::Identifier(id) => Some(id.name.as_str()),
        Expression::StaticMemberExpression(member) => expression_root(&member.object),
        _ => None,
    }
}

/// The identifier a type name only names: `X` or `X.Y`.
fn type_name_root<'a>(name: &TSTypeName<'a>) -> Option<&'a str> {
    match name {
        TSTypeName::IdentifierReference(id) => Some(id.name.as_str()),
        TSTypeName::QualifiedName(qualified) => type_name_root(&qualified.left),
        _ => None,
    }
}

/// Import bindings and the exports that only name a binding, from the top-level statements.
fn bindings<'a>(program: &Program<'a>) -> (Vec<(&'a str, &'a str)>, Vec<NamedExport<'a>>) {
    let mut imported = Vec::new();
    let mut named = Vec::new();
    let mut push = |name: Option<&'a str>, span: oxc_span::Span| {
        if let Some(name) = name {
            named.push(NamedExport {
                name,
                start: span.start,
                end: span.end,
            });
        }
    };
    for statement in &program.body {
        match statement {
            Statement::ImportDeclaration(d) => {
                for specifier in d.specifiers.iter().flatten() {
                    imported.push((specifier.local().name.as_str(), d.source.value.as_str()));
                }
            }
            Statement::ExportNamedDeclaration(d) if d.source.is_some() => {}
            Statement::ExportNamedDeclaration(d) => match &d.declaration {
                None => {
                    for specifier in &d.specifiers {
                        let name = match &specifier.local {
                            ModuleExportName::IdentifierName(id) => Some(id.name.as_str()),
                            ModuleExportName::IdentifierReference(id) => Some(id.name.as_str()),
                            ModuleExportName::StringLiteral(_) => None,
                        };
                        push(name, specifier.span);
                    }
                }
                Some(Declaration::TSTypeAliasDeclaration(alias)) => {
                    if let TSType::TSTypeReference(reference) = &alias.type_annotation {
                        if reference.type_arguments.is_none() {
                            push(type_name_root(&reference.type_name), d.span);
                        }
                    }
                }
                Some(Declaration::VariableDeclaration(variables)) => {
                    for declarator in &variables.declarations {
                        push(declarator.init.as_ref().and_then(expression_root), d.span);
                    }
                }
                Some(_) => {}
            },
            Statement::ExportDefaultDeclaration(d) => {
                push(
                    d.declaration.as_expression().and_then(expression_root),
                    d.span,
                );
            }
            _ => {}
        }
    }
    (imported, named)
}

/// Parses `text` into `allocator` and collects its facts. `None` when the file does not parse.
pub fn parse<'a>(allocator: &'a Allocator, path: &Path, text: &'a str) -> Option<Facts<'a>> {
    let source_type = SourceType::from_path(path).ok()?;
    // ESTree, which the rules are written against, has no parenthesized expressions.
    let options = ParseOptions {
        preserve_parens: false,
        ..ParseOptions::default()
    };
    let parsed = Parser::new(allocator, text, source_type)
        .with_options(options)
        .parse();
    if parsed.panicked || !parsed.diagnostics.is_empty() {
        return None;
    }
    let program = &parsed.program;
    let mut collector = Collector {
        specifiers: Vec::new(),
        exports: Vec::new(),
    };
    collector.visit_program(program);
    let mut statements: Vec<TopStatement> = Vec::new();
    for directive in &program.directives {
        statements.push(TopStatement {
            kind: StmtKind::Other,
            start: directive.span.start,
            end: directive.span.end,
            source: None,
            has_declaration: false,
            module_marker: false,
            exports_nothing: false,
        });
    }
    for statement in &program.body {
        statements.push(top_statement(statement));
    }
    // ESTree's Program starts at its first statement or directive and always ends at the end of the file.
    let start = if statements.is_empty() {
        text.len() as u32
    } else {
        statements.iter().map(|s| s.start).min().unwrap_or(0)
    };
    let end = text.len() as u32;
    let (imported, named_exports) = bindings(program);
    Some(Facts {
        imported,
        named_exports,
        program_start: start,
        program_end: end,
        specifiers: collector.specifiers,
        exports: collector.exports,
        statements,
        suppressions: crate::directives::Suppressions::collect(text, &program.comments),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(source: &str) -> (u32, u32) {
        let allocator = Allocator::default();
        let facts = parse(&allocator, Path::new("a.ts"), source).unwrap();
        (facts.program_start, facts.program_end)
    }

    #[test]
    fn program_starts_at_the_first_statement_and_ends_with_the_file() {
        assert_eq!(range("const a = 1;\n"), (0, 13));
        assert_eq!(range("// lead\nconst a = 1;\n\n\n"), (8, 23));
        assert_eq!(
            range("#!/usr/bin/env bun\n\"use strict\";\nconst a = 1;  \n"),
            (19, 48)
        );
        assert_eq!(range("/* only */\n"), (11, 11));
        assert_eq!(range(""), (0, 0));
    }

    #[test]
    fn files_that_do_not_parse_are_skipped() {
        assert!(parse(&Allocator::default(), Path::new("a.ts"), "const = ;").is_none());
    }
}
