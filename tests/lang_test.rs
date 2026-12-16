//! Product-agnostic tests for tree-sitter symbol and import extraction across TS, JS, Rust, Python, Ruby, Go, and Swift.

use codefind::lang::{ExportedSymbol, ImportStmt, extract_exports, extract_imports, spec_for_path};

fn sym(name: &str, line: usize) -> ExportedSymbol {
    ExportedSymbol {
        name: name.to_string(),
        line,
    }
}

fn imp(specifier: &str, names: &[&str], reexport: bool, line: usize) -> ImportStmt {
    ImportStmt {
        specifier: specifier.to_string(),
        names: names.iter().map(|s| (*s).to_string()).collect(),
        reexport,
        line,
    }
}

#[test]
fn registry_maps_expected_extensions_case_insensitively() {
    for path in [
        "a.ts", "a.mts", "a.cts", "a.tsx", "a.js", "a.mjs", "a.cjs", "a.jsx", "a.rs", "a.py", "a.pyi", "a.go",
        "a.swift", "a.TSX", "a.RS", "a.PY", "a.GO", "a.SWIFT",
    ] {
        assert!(spec_for_path(path).is_some(), "expected spec for {path}");
    }
    for path in ["a.rb", "a.rake", "a.gemspec", "a.ru", "a.jbuilder", "a.RB"] {
        assert!(spec_for_path(path).is_some(), "expected spec for {path}");
    }
    for path in ["a.txt", "a.md", "a.json", "noext"] {
        assert!(spec_for_path(path).is_none(), "expected no spec for {path}");
    }
    assert!(extract_exports("README.md", "export const x = 1").is_empty());
    assert!(extract_imports("README.md", "import { x } from './x'").is_empty());
}

#[test]
fn ts_exports_declarations_defaults_destructured_and_local_clauses() {
    let source = r#"
export function greet(name: string) { return name }
export async function fetchItem() { return 1 }
export function* sequence() { yield 1 }
export const answer = 42, secondary = 99
export let counter = 0
export var legacy = true
export class Engine {}
export abstract class BaseWorker {}
export type Token = string
export interface Registry { size: number }
export enum Mode { Fast, Slow }
export const enum Flag { On = 1 }
export namespace Tools { export const nested = 1 }
export declare const ambientVal: number
export declare function ambientFn(): void
export declare abstract class AmbientBase {}
export const { alpha, beta: renamedBeta, gamma = 1, nested: { inner, innerDef = 2 } = {}, ...restObj } = sourceObj
export const [first, , second = 2, ...restArr] = sourceArr
const localA = 1
const localB = 2
export { localA, localB as exportedB }
export { remoteOnly } from './remote'
export * from './star'
"#;

    let exports = extract_exports("src/example.ts", source);
    assert_eq!(
        exports,
        vec![
            sym("greet", 2),
            sym("fetchItem", 3),
            sym("sequence", 4),
            sym("answer", 5),
            sym("secondary", 5),
            sym("counter", 6),
            sym("legacy", 7),
            sym("Engine", 8),
            sym("BaseWorker", 9),
            sym("Token", 10),
            sym("Registry", 11),
            sym("Mode", 12),
            sym("Flag", 13),
            sym("Tools", 14),
            sym("ambientVal", 15),
            sym("ambientFn", 16),
            sym("AmbientBase", 17),
            sym("alpha", 18),
            sym("renamedBeta", 18),
            sym("gamma", 18),
            sym("inner", 18),
            sym("innerDef", 18),
            sym("restObj", 18),
            sym("first", 19),
            sym("second", 19),
            sym("restArr", 19),
            sym("localA", 22),
            sym("exportedB", 22),
        ]
    );
}

#[test]
fn ts_default_exports_and_deduplication() {
    let fn_default = "export default async function MainHandler() {}\n";
    assert_eq!(
        extract_exports("src/handler.ts", fn_default),
        vec![sym("MainHandler", 1)]
    );

    let class_default = "export default abstract class ServiceBase {}\n";
    assert_eq!(
        extract_exports("src/service.ts", class_default),
        vec![sym("ServiceBase", 1)]
    );

    let ident_default = "function Panel() {}\nexport default Panel\n";
    assert_eq!(extract_exports("src/panel.ts", ident_default), vec![sym("Panel", 2)]);

    let anon_default = "export default () => 42\nexport default function () {}\n";
    assert!(extract_exports("src/anon.ts", anon_default).is_empty());

    let overloaded = r#"
export function parse(input: string): number
export function parse(input: number): number
export function parse(input: string | number): number { return Number(input) }
"#;
    assert_eq!(extract_exports("src/overload.ts", overloaded), vec![sym("parse", 2)]);

    let typed_and_type_exports = r#"
export const { key, 'kebab-key': [firstVal, secondVal], opt = 1 }: Record<string, any> = obj
export type { Foo, Bar as Baz }
export declare interface Config { debug: boolean }
export declare enum Kind { A, B }
export declare type Id = string
"#;
    assert_eq!(
        extract_exports("src/typed.ts", typed_and_type_exports),
        vec![
            sym("key", 2),
            sym("firstVal", 2),
            sym("secondVal", 2),
            sym("opt", 2),
            sym("Foo", 3),
            sym("Baz", 3),
            sym("Config", 4),
            sym("Kind", 5),
            sym("Id", 6),
        ]
    );
}

#[test]
fn ts_and_tsx_imports_reexports_dynamic_and_type_imports() {
    let source = r#"
import DefaultItem from './default'
import { alpha, beta as localBeta, type Gamma } from './named'
import DefaultToo, { delta } from './mixed'
import * as ns from './namespace'
import type { OnlyType } from './types'
import './side-effect'
import legacy = require('./legacy-cjs')
export { one, two as renamedTwo } from './reexport-named'
export { default as Card } from './card'
export * from './reexport-all'
export * as bundle from './reexport-ns'
export function Widget() {
  const lazy = () => import('./lazy-chunk')
  const dynamic = import(variablePath)
  const req = require('./sync-dep')
  const fake = loader.require('./not-an-import')
  return <section>{lazy && dynamic && req && fake}</section>
}
"#;

    let imports = extract_imports("src/Widget.tsx", source);
    assert_eq!(
        imports,
        vec![
            imp("./default", &["default"], false, 2),
            imp("./named", &["alpha", "beta", "Gamma"], false, 3),
            imp("./mixed", &["default", "delta"], false, 4),
            imp("./namespace", &["*"], false, 5),
            imp("./types", &["OnlyType"], false, 6),
            imp("./side-effect", &[], false, 7),
            imp("./legacy-cjs", &["*"], false, 8),
            imp("./reexport-named", &["one", "renamedTwo"], true, 9),
            imp("./card", &["Card"], true, 10),
            imp("./reexport-all", &["*"], true, 11),
            imp("./reexport-ns", &["bundle"], true, 12),
            imp("./lazy-chunk", &["*"], false, 14),
            imp("./sync-dep", &["*"], false, 16),
        ]
    );

    let exports = extract_exports("src/Widget.tsx", source);
    assert_eq!(exports, vec![sym("Widget", 13)]);
}

#[test]
fn js_jsx_mjs_cjs_and_commonjs_exports_and_imports() {
    let cjs_obj = r#"
const helper = require('./helper')
exports.directProp = 1
module.exports.nestedProp = () => helper()
module.exports = {
  shorthand,
  aliased: helper,
  methodProp() { return 1 },
}
"#;
    assert_eq!(
        extract_exports("lib/index.cjs", cjs_obj),
        vec![
            sym("directProp", 3),
            sym("nestedProp", 4),
            sym("shorthand", 6),
            sym("aliased", 7),
            sym("methodProp", 8),
        ]
    );
    assert_eq!(
        extract_imports("lib/index.cjs", cjs_obj),
        vec![imp("./helper", &["*"], false, 2)]
    );

    let cjs_fn = "module.exports = function createClient() { return {} }\n";
    assert_eq!(extract_exports("lib/fn.js", cjs_fn), vec![sym("createClient", 1)]);

    let cjs_class = "module.exports = class Runner {}\n";
    assert_eq!(extract_exports("lib/cls.js", cjs_class), vec![sym("Runner", 1)]);

    let jsx_source = r#"
import React from 'react'
export function Badge({ label }) {
  return <span>{label}</span>
}
"#;
    assert_eq!(extract_exports("ui/Badge.jsx", jsx_source), vec![sym("Badge", 3)]);
    assert_eq!(
        extract_imports("ui/Badge.jsx", jsx_source),
        vec![imp("react", &["default"], false, 2)]
    );

    let mjs_source = "export const version = '1.0'\nimport { read } from './io.mjs'\n";
    assert_eq!(extract_exports("bin/tool.mjs", mjs_source), vec![sym("version", 1)]);
    assert_eq!(
        extract_imports("bin/tool.mjs", mjs_source),
        vec![imp("./io.mjs", &["read"], false, 2)]
    );

    let mts_source = "export type Id = string\nexport const make = () => 'id'\n";
    assert_eq!(
        extract_exports("src/id.mts", mts_source),
        vec![sym("Id", 1), sym("make", 2)]
    );
}

#[test]
fn rust_exports_pub_visibilities_methods_and_macros() {
    let source = r#"
pub fn top_fn() {}
pub(crate) async fn crate_async_fn() {}
pub(super) unsafe fn super_unsafe_fn() {}
pub(in crate::parent) const fn scoped_const_fn() {}
pub extern "C" fn abi_fn() {}
pub(self) fn private_pub_self() {}
fn private_fn() {}

pub struct Record {
    pub field: usize,
}
pub enum Status { Ok, Err }
pub union Bits { a: u32, b: f32 }
pub trait Runner { fn run(&self); }
pub type Alias = u64;
pub const LIMIT: usize = 10;
pub static GLOBAL: usize = 0;
pub mod child;

impl Record {
    pub fn build() -> Self { Self { field: 0 } }
    fn helper(&self) {}
}

#[macro_export]
#[doc = "creates a record"]
macro_rules! make_record {
    () => {};
}

fn outer_with_local() {
    pub struct LocalOnly;
    let _ = LocalOnly;
}

#[cfg(test)]
mod tests {
    pub fn test_only_helper() {}
}
"#;

    let exports = extract_exports("src/lib.rs", source);
    assert_eq!(
        exports,
        vec![
            sym("top_fn", 2),
            sym("crate_async_fn", 3),
            sym("super_unsafe_fn", 4),
            sym("scoped_const_fn", 5),
            sym("abi_fn", 6),
            sym("Record", 10),
            sym("Status", 13),
            sym("Bits", 14),
            sym("Runner", 15),
            sym("Alias", 16),
            sym("LIMIT", 17),
            sym("GLOBAL", 18),
            sym("child", 19),
            sym("build", 22),
            sym("make_record", 28),
        ]
    );
}

#[test]
fn rust_imports_mod_use_nested_lists_and_pub_reexports() {
    let source = r#"
mod internal;
pub mod exposed;
mod inline_mod {
    pub fn inside() {}
}

use std::collections::HashMap;
use crate::engine::Planner;
use crate::foo::{self, bar, baz as qux, sub::{Alpha, Beta}};
use super::shared;
use super::super::root_item::Item;
use self::local::Helper;
use crate::glob_mod::*;
pub use crate::reexported::{Original, Source as Renamed};
pub(crate) use super::internal_reexport::*;
use crate::Trait as _;
use crate::{root_a, root_b};
fn inside_fn() {
    use crate::lazy::Dep;
    let _ = Dep;
}
"#;

    let imports = extract_imports("src/worker.rs", source);
    assert_eq!(
        imports,
        vec![
            imp("mod::internal", &["*"], false, 2),
            imp("mod::exposed", &["*"], false, 3),
            imp("crate::engine", &["Planner"], false, 9),
            imp("crate::foo", &["*", "bar", "baz"], false, 10),
            imp("crate::foo::sub", &["Alpha", "Beta"], false, 10),
            imp("super", &["shared"], false, 11),
            imp("super::super::root_item", &["Item"], false, 12),
            imp("self::local", &["Helper"], false, 13),
            imp("crate::glob_mod", &["*"], false, 14),
            imp("crate::reexported", &["Original", "Renamed"], true, 15),
            imp("super::internal_reexport", &["*"], true, 16),
            imp("crate", &["Trait"], false, 17),
            imp("crate", &["root_a", "root_b"], false, 18),
            imp("crate::lazy", &["Dep"], false, 20),
        ]
    );
}

#[test]
fn rust_inline_mod_uses_adjust_super_and_skip_self() {
    let source = r#"
#[cfg(test)]
mod tests {
    use super::*;
    use super::same_file_fn;
    use super::super::sibling::Item;
    use super::super::ParentItem;
    use crate::other::Dep;
    use self::local::Helper;

    mod nested {
        use super::super::in_same_file;
        use super::super::super::sibling::DeepItem;
    }
}
"#;

    let imports = extract_imports("src/feature.rs", source);
    assert_eq!(
        imports,
        vec![
            imp("super::sibling", &["Item"], false, 6),
            imp("super", &["ParentItem"], false, 7),
            imp("crate::other", &["Dep"], false, 8),
            imp("super::sibling", &["DeepItem"], false, 13),
        ]
    );
}

#[test]
fn rust_attributes_survive_intervening_comments() {
    let source = r#"
#[macro_export]
/// Doc comment between attribute and macro.
macro_rules! doc_macro {
    () => {};
}

#[macro_export]
/* Block comment between attribute and macro. */
macro_rules! block_doc_macro {
    () => {};
}

#[cfg(test)]
// Line comment between cfg(test) and module.
mod tests {
    pub fn leaked_helper() {}
}

#[cfg(test)]
/* Block comment between cfg(test) and module. */
mod more_tests {
    pub fn also_leaked() {}
}
"#;

    let exports = extract_exports("src/macros.rs", source);
    assert_eq!(exports, vec![sym("doc_macro", 4), sym("block_doc_macro", 10)]);
}

#[test]
fn python_exports_functions_classes_decorators_and_constants() {
    let source = r#"
MAX_RETRIES = 3
API_VERSION: str = "v1"
TIMEOUT: int
MIN_LIMIT = MAX_LIMIT = 10
_SECRET = "hidden"
lowercase_var = 1
MixedCase = 2

def build_client():
    def inner_helper():
        pass
    return inner_helper

async def fetch_record():
    return None

def _private_fn():
    pass

@cache
def decorated_fn():
    return 1

@dataclass
class EngineConfig:
    def method(self):
        pass

class Worker:
    pass

class _InternalState:
    pass
"#;

    let exports = extract_exports("pkg/service.py", source);
    assert_eq!(
        exports,
        vec![
            sym("MAX_RETRIES", 2),
            sym("API_VERSION", 3),
            sym("TIMEOUT", 4),
            sym("MIN_LIMIT", 5),
            sym("MAX_LIMIT", 5),
            sym("build_client", 10),
            sym("fetch_record", 15),
            sym("decorated_fn", 22),
            sym("EngineConfig", 26),
            sym("Worker", 30),
        ]
    );

    let stub = "DEFAULT_PORT: int\ndef open_conn() -> None: ...\n";
    assert_eq!(
        extract_exports("pkg/service.pyi", stub),
        vec![sym("DEFAULT_PORT", 1), sym("open_conn", 2)]
    );
}

#[test]
fn python_exports_respect_explicit_all_list_and_tuple() {
    let list_source = r#"
from .sub import Reexported

def public_fn():
    pass

def omitted_fn():
    pass

default_instance = object()

__all__ = [
    "public_fn",
    "default_instance",
    "Reexported",
]
"#;
    assert_eq!(
        extract_exports("pkg/__init__.py", list_source),
        vec![sym("public_fn", 4), sym("default_instance", 10), sym("Reexported", 12),]
    );

    let tuple_source = r#"
class Alpha:
    pass

__all__: tuple[str, ...] = ('Alpha', "External")
__all__ += ["Extra"]
"#;
    assert_eq!(
        extract_exports("pkg/tuple_all.py", tuple_source),
        vec![sym("Alpha", 2), sym("External", 5), sym("Extra", 6)]
    );

    let dynamic_all = r#"
def fallback_fn():
    pass

__all__ = [name for name in globals()]
"#;
    assert_eq!(
        extract_exports("pkg/dynamic.py", dynamic_all),
        vec![sym("fallback_fn", 2)]
    );
}

#[test]
fn python_imports_plain_aliased_from_relative_and_wildcard() {
    let source = r#"
import os
import json as json_mod
import sys, pathlib as pl
from pkg.mod import alpha, beta as local_beta
from .sibling import helper
from . import local_mod
from ..parent import *
from .. import root_util
from pkg.multi import (
    first_item,
    second_item as sec,
)

if TYPE_CHECKING:
    from pkg.types import Record
"#;

    let imports = extract_imports("pkg/app.py", source);
    assert_eq!(
        imports,
        vec![
            imp("os", &["*"], false, 2),
            imp("json", &["*"], false, 3),
            imp("sys", &["*"], false, 4),
            imp("pathlib", &["*"], false, 4),
            imp("pkg.mod", &["alpha", "beta"], false, 5),
            imp(".sibling", &["helper"], false, 6),
            imp(".", &["local_mod"], false, 7),
            imp("..parent", &["*"], false, 8),
            imp("..", &["root_util"], false, 9),
            imp("pkg.multi", &["first_item", "second_item"], false, 10),
            imp("pkg.types", &["Record"], false, 16),
        ]
    );
}

#[test]
fn go_exports_capitalized_declarations_and_grouped_specs() {
    let source = r#"
package worker

func Start() {}
func init() {}
func helper() {}

type Client struct {
    Endpoint string
}

type (
    Record struct{}
    Alias = string
    internalType int
)

var DefaultTimeout = 30
var ExportedA, unexportedB = 1, 2

var (
    GlobalPool = 4
    localPool  = 2
)

const MaxRetries = 5
const FirstConst, secondConst = "a", "b"

const (
    StatusReady = iota
    statusHidden
)

func (c *Client) Fetch() error {
    const LocalConst = 1
    return nil
}

func (c *Client) retry() {}
"#;

    let exports = extract_exports("internal/worker.go", source);
    assert_eq!(
        exports,
        vec![
            sym("Start", 4),
            sym("Client", 8),
            sym("Record", 13),
            sym("Alias", 14),
            sym("DefaultTimeout", 18),
            sym("ExportedA", 19),
            sym("GlobalPool", 22),
            sym("MaxRetries", 26),
            sym("FirstConst", 27),
            sym("StatusReady", 30),
            sym("Fetch", 34),
        ]
    );
}

#[test]
fn go_imports_single_grouped_aliased_dot_and_blank() {
    let source = r#"
package main

import "fmt"
import `strings`

import (
    "net/http"
    alias "example.com/pkg/path"
    . "math"
    _ "net/http/pprof"
)
"#;

    let imports = extract_imports("cmd/main.go", source);
    assert_eq!(
        imports,
        vec![
            imp("fmt", &["*"], false, 4),
            imp("strings", &["*"], false, 5),
            imp("net/http", &["*"], false, 8),
            imp("example.com/pkg/path", &["*"], false, 9),
            imp("math", &["*"], false, 10),
            imp("net/http/pprof", &[], false, 11),
        ]
    );
}

#[test]
fn swift_exports_public_open_types_members_and_extensions() {
    let source = r#"
public func topLevel() {}
internal func internalFn() {}
private func privateFn() {}
fileprivate func filePrivateFn() {}
package func packageFn() {}
func implicitInternal() {}

public let GlobalVersion = "1.0"
public var mutableFlag = false
public private(set) var readOnlyCount = 0
private let hiddenFlag = true

public typealias Identifier = String
internal typealias HiddenAlias = Int

public protocol Runnable {
    func run()
}

public struct Service {
    public let name: String
    public static let shared = Service(name: "main")
    public static func make() -> Service { Service(name: "new") }
    @MainActor public func execute() {}
    func internalMethod() {}
    public struct Nested {}
}

open class BaseController {
    open func handle() {}
    private func cleanup() {}
}

public enum Mode {
    case fast
    public static var defaultMode: Mode { .fast }
}

public actor Coordinator {
    public func sync() {}
}

internal struct HiddenBox {
    public func notReallyExported() {}
}

public extension Service {
    func extendedAction() {}
    private func extensionPrivate() {}
}

extension Service {
    public func explicitPublicExt() {}
    func implicitInternalExt() {}
}
"#;

    let exports = extract_exports("Sources/Service.swift", source);
    assert_eq!(
        exports,
        vec![
            sym("topLevel", 2),
            sym("GlobalVersion", 9),
            sym("mutableFlag", 10),
            sym("readOnlyCount", 11),
            sym("Identifier", 14),
            sym("Runnable", 17),
            sym("Service", 21),
            sym("shared", 23),
            sym("make", 24),
            sym("execute", 25),
            sym("Nested", 27),
            sym("BaseController", 30),
            sym("handle", 31),
            sym("Mode", 35),
            sym("defaultMode", 37),
            sym("Coordinator", 40),
            sym("sync", 41),
            sym("extendedAction", 49),
            sym("explicitPublicExt", 54),
        ]
    );
}

#[test]
fn swift_imports_plain_qualified_kind_testable_and_exported() {
    let source = r#"
import Foundation
import UIKit.UIView
import struct Foo.Bar
import func Darwin.C.sqrt
@testable import App
@_exported import Core
"#;

    let imports = extract_imports("Sources/Imports.swift", source);
    assert_eq!(
        imports,
        vec![
            imp("Foundation", &["*"], false, 2),
            imp("UIKit.UIView", &["*"], false, 3),
            imp("Foo", &["Bar"], false, 4),
            imp("Darwin.C", &["sqrt"], false, 5),
            imp("App", &["*"], false, 6),
            imp("Core", &["*"], true, 7),
        ]
    );
}

#[test]
fn ruby_exports_qualified_constants_and_public_methods_only() {
    let source = r#"
# frozen_string_literal: true
require "json"
require_relative "ledger/entry"

module Courier
  class Parcel < ApplicationRecord
    STATUSES = %w[draft paid].freeze
    Line = Struct.new(:amount)
    attr_reader :total, :currency
    scope :delayed, -> { where(paid: false) }

    def self.build(attrs); end

    class << self
      def import(rows); end

      private

      def parse(row); end
    end

    def initialize(total); end
    def charge!(card); end
    def paid?; end
    def legacy_total; end
    private :legacy_total
    memoize def tax; end
    private def rounding; end

    private

    def audit; end
    attr_writer :secret
  end

  class Parcel::Reroute; end
end

def top_level_helper; end
"#;

    assert_eq!(
        extract_exports("app/models/courier/parcel.rb", source),
        vec![
            sym("Courier::Parcel", 7),
            sym("Courier::Parcel::STATUSES", 8),
            sym("Courier::Parcel::Line", 9),
            sym("total", 10),
            sym("currency", 10),
            sym("delayed", 11),
            sym("build", 13),
            sym("import", 16),
            sym("charge!", 24),
            sym("paid?", 25),
            sym("tax", 28),
            sym("Courier::Parcel::Reroute", 37),
            sym("top_level_helper", 40),
        ]
    );
}

#[test]
fn ruby_exports_keep_modules_that_hold_more_than_nested_definitions() {
    let namespace_only = "module Outer\n  module Inner\n    class Leaf; end\n  end\nend\n";
    assert_eq!(
        extract_exports("lib/outer/inner/leaf.rb", namespace_only),
        vec![sym("Outer::Inner::Leaf", 3)]
    );

    let real_module = "module Outer\n  LIMIT = 3\n  def self.configure; end\n  private_constant :LIMIT\nend\n";
    assert_eq!(
        extract_exports("lib/outer.rb", real_module),
        vec![sym("Outer", 1), sym("configure", 3)]
    );

    let rake = "def seed_helper; end\n\nnamespace :db do\n  task seed: :environment do\n  end\nend\n";
    assert_eq!(
        extract_exports("lib/tasks/seed.rake", rake),
        vec![sym("seed_helper", 1)]
    );
}

#[test]
fn ruby_imports_requires_and_constant_references_with_lexical_nesting() {
    let source = r#"
require "json"
require_relative "ledger/entry"
require_relative "../shared"

module Courier
  class Parcel < Base
    include Auditable
    LIMIT = Ledger::MAX

    def charge!
      Carrier.charge(total)
      Carrier.reroute(total)
      ::Audit::Log.record(self)
      Ledger::Entry.new
    rescue Carrier::Error
      nil
    end
  end
end
"#;

    assert_eq!(
        extract_imports("app/models/courier/parcel.rb", source),
        vec![
            imp("json", &["*"], false, 2),
            imp("./ledger/entry", &["*"], false, 3),
            imp("../shared", &["*"], false, 4),
            imp("const:Courier|Base", &[], false, 7),
            imp("const:Courier::Parcel|Auditable", &[], false, 8),
            imp("const:Courier::Parcel|Ledger::MAX", &[], false, 9),
            imp("const:Courier::Parcel|Carrier", &["charge", "reroute"], false, 12),
            imp("const:Courier::Parcel|::Audit::Log", &["record"], false, 14),
            imp("const:Courier::Parcel|Ledger::Entry", &["new"], false, 15),
            imp("const:Courier::Parcel|Carrier::Error", &[], false, 16),
        ]
    );
}

#[test]
fn ruby_visibility_changes_apply_to_the_matching_kind_of_symbol() {
    let source = r#"
class Dock
  def self.moor; end
  def moor; end
  private :moor
  def self.hidden_cm; end
  def hidden_cm; end
  private_class_method :hidden_cm
  private
  def later; end
  public :later
  class Winch; def pull; end; end
  private_constant :Winch
  LIMIT ||= 3
  class << self
    def berth; end
  end
  private_class_method :berth
end
"#;

    assert_eq!(
        extract_exports("app/models/dock.rb", source),
        vec![
            sym("Dock", 2),
            sym("moor", 3),
            sym("hidden_cm", 7),
            sym("later", 10),
            sym("Dock::LIMIT", 14),
        ]
    );
}

#[test]
fn ruby_exports_concern_blocks_and_subclassed_namespaces() {
    let source = r#"
module Trackable
  extend ActiveSupport::Concern
  included do
    scope :tracked, -> { all }
    def touch_track; end
  end
  class_methods do
    def track_all; end
  end
  def track!; end
end
class Fleet < Base
  class Ship; end
end
"#;

    assert_eq!(
        extract_exports("app/models/concerns/trackable.rb", source),
        vec![
            sym("Trackable", 2),
            sym("tracked", 5),
            sym("touch_track", 6),
            sym("track_all", 9),
            sym("track!", 11),
            sym("Fleet", 13),
            sym("Fleet::Ship", 14),
        ]
    );
}

#[test]
fn ruby_imports_skip_constants_scoped_to_a_runtime_value() {
    let source =
        "class A\n  def run(payload)\n    payload::Helper\n    self.class::LIMIT\n    Real::Thing\n  end\nend\n";
    assert_eq!(
        extract_imports("app/a.rb", source),
        vec![imp("const:A|Real::Thing", &[], false, 5)]
    );
}

#[test]
fn ruby_extractors_survive_malformed_and_empty_input() {
    for source in [
        "",
        "class <<",
        "class A::\n  def oops(\n @@@ <<<<\nend end end",
        "def \u{0}\u{fffd}",
    ] {
        let _ = extract_exports("broken.rb", source);
        let _ = extract_imports("broken.rb", source);
    }
}
