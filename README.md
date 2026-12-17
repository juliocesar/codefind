# codefind

Fast local code and docs search for coding agents and developers. One Rust binary backed by `tree-sitter` and bundled SQLite FTS5, with zero background daemon and automatic incremental indexing on every query.

`codefind` ranks a git repository's tracked source files and markdown documentation by domain terms, symbols, paths, and code bodies. It also traces import neighbourhoods through barrel re-exports and `tsconfig.json` aliases, outlines folders in one shot, and extracts opening file headers.

## Install

### Install script (macOS and Linux)

```bash
curl -fsSL https://raw.githubusercontent.com/juliocesar/codefind/main/install.sh | sh
```

It downloads the prebuilt binary for your OS and architecture from the latest GitHub Release, checks it against the release's `checksums.txt`, and installs it to `~/.local/bin`. Set `CODEFIND_INSTALL_DIR` to install somewhere else, or `CODEFIND_VERSION` (such as `v0.2.0`) to pin a release. Linux binaries are statically linked, so they run on any distro.

### Homebrew (macOS and Linux)

```bash
brew install juliocesar/tap/codefind
```

### Cargo

With [cargo-binstall](https://github.com/cargo-bins/cargo-binstall), which downloads the same prebuilt binary instead of compiling:

```bash
cargo binstall codefind
```

Or compile it from crates.io, which needs Rust 1.99.1 or newer and a C compiler:

```bash
cargo install codefind --locked
```

### Build from source

Prerequisites:

- Rust toolchain via [rustup](https://rustup.rs) (pinned to `1.99.1` in `rust-toolchain.toml`, with `rustfmt` and `clippy`)
- `git` on `PATH` (used to list tracked files via `git ls-files`)
- A C compiler (Xcode Command Line Tools on macOS, `cc` on Linux) for compiling bundled SQLite and `tree-sitter` grammars

```bash
git clone https://github.com/juliocesar/codefind.git
cd codefind
cargo install --path . --locked
```

Or build the release binary and link it onto `PATH`:

```bash
cargo build --release --locked
ln -sf "$(pwd)/target/release/codefind" ~/.local/bin/codefind
```

The first release build compiles bundled SQLite and the seven `tree-sitter` grammars (~15 to 30 seconds on Apple Silicon). Incremental rebuilds after editing `src/` take a few seconds.

## Why not just let an LLM use grep?

`rg` and `grep` are unbeatable when you already know the exact literal string or regex you want. Keep using them for that.

They are a poor fit for **discovery**, which is where coding agents spend most of their early turns:

- "Where does billing live?"
- "How does the background job queue retry failed work?"
- "What defines `createSession`, and what calls it?"
- "What files live in `src/workflows` and what does each one do?"

When an LLM answers those questions with `grep`, the loop looks like this:

1. Guess one or two keywords and run `rg`.
2. Receive hundreds or thousands of unranked lines from tests, comments, fixtures, and unrelated callers.
3. Run 3 to 5 narrower regexes trying to separate definitions from mentions.
4. Open half a dozen candidate files just to read their top 50 lines and throw most of them away.

Every noisy match burns context tokens, adds tool round trips, and dilutes the model's attention before it even reaches the real task.

`codefind` replaces that loop with one ranked call:

- **Domain queries return ranked files**, not raw line dumps. Each hit shows the file path, a one-line summary (its opening header comment, or its exported symbols if it has no header), and at most two high-signal code lines (skipping comments and import boilerplate).
- **Exact symbol queries jump straight to the definition.** Searching `createSession` prints `createSession is defined at src/auth/session.ts:42` at the top and ranks the defining file first.
- **Test files are down-weighted automatically** unless your query asks for tests (words like `test`, `spec`, `fixture`, `mock`).
- **Import neighbourhoods (`--near`) replace manual import chasing.** One call lists everything a file imports and everything that imports it, following barrel files (`export { ... } from`, `export * from`), workspace `package.json` exports, `tsconfig.json` path aliases like `@/*`, ESM `.js` to `.ts` rewrites, Rust `mod` / `crate::` / `super::` paths, Python absolute and relative imports (through package `__init__.py` re-exports), and Ruby constant references (which is how Rails code depends on other files under Zeitwerk autoloading, where there are no import statements to follow).
- **Folder outlines (`--tree`) orient an agent in one command** instead of opening every file in a directory.
- **Markdown docs are indexed alongside code** by headings and bold-led paragraphs, so architectural rules and design notes surface naturally alongside the code that implements them.

### When to use which

| Task | Tool |
| --- | --- |
| Find where a feature, concept, or rule lives | `codefind <2 to 4 words>` |
| Find where a symbol is defined and what calls it | `codefind --near <symbol>` |
| See what a file imports and what depends on it | `codefind --near <path>` |
| Understand every file in a folder | `codefind --tree <dir>` |
| Find every exact occurrence of a literal string or regex | `rg` / `grep` |

## Token consumption comparison

Measured on a 3,053-file TypeScript and Rust monorepo (with file headers) and a 1,429-file headerless TypeScript web app. Token counts are estimated at 4 characters per token.

| Discovery task | `codefind` output | Raw `rg` or file reads | Reduction |
| --- | --- | --- | --- |
| Two-word domain query (`--limit 5`, 3k-file repo) | 1.3 KB (~330 tokens) | 179 KB (~45k tokens) on one term, 738 KB (~185k tokens) on the other | >130x fewer tokens |
| Four-word concept query (`--limit 5`, 3k-file repo) | 1.1 KB (~280 tokens) | 6.5 KB to 70 KB (~1.6k to 17.5k tokens) of unranked hits | 6x to 60x fewer tokens |
| Two-word query on a 1.4k-file headerless TS app (`--limit 5`) | 0.9 KB (~235 tokens) | 29 KB (~7.4k tokens) to 420 KB (~105k tokens) | 30x to 440x fewer tokens |
| Outline a 158-file folder (`--tree`) | 26 KB (~6.5k tokens) | 221 KB (~55k tokens) reading 30 lines per file, 605 KB (~151k tokens) full | 8x to 23x fewer tokens |
| Outline a 171-file folder (`--tree`) | 30 KB (~7.4k tokens) | 312 KB (~78k tokens) reading 30 lines per file, 1.5 MB (~379k tokens) full | 11x to 51x fewer tokens |

In practice, the savings compound across a session because the agent usually lands on the right file in one call instead of burning 3 to 5 exploratory tool calls first.

## Performance and precision

Measured on Apple Silicon (M-series, release build) across two real repositories:

| Repository | Cold first run (index + query) | Warm subsequent run | After 1 file edit | After 10 file edits | SQLite cache size |
| --- | --- | --- | --- | --- | --- |
| 3,053-file TS + Rust monorepo (with headers) | ~530 ms | ~19 ms | ~21 ms | ~32 ms | 13.8 MB |
| 1,429-file headerless TS web app | ~150 ms | ~16 ms | ~18 ms | ~29 ms | 2.6 MB |

Precision on benchmark suites over those same two repositories:

- **3,053-file repo (50-query suite):**
  - 40 core queries (domain, stemmed inflections, symbols, markdown rules): **77.5% Top-1, 90.0% Top-3, 100% Top-10, 0.851 MRR@10**
  - 10 body-only queries (internal constants, SQL locks, string literals, UI hooks): **60.0% Top-1, 80.0% Top-3, 100% Top-10, 0.733 MRR@10**
- **1,429-file headerless repo (15-query suite):**
  - **93.3% Top-1, 100% Top-3, 100% Top-10, 0.967 MRR@10**

## How it updates itself

There is no background watcher daemon and no manual `codefind index` command to forget.

On every invocation, `codefind`:

1. Lists tracked files via `git ls-files`.
2. Stats every tracked file in parallel with `rayon`, comparing `(mtime_ms, size)` against the SQLite `files` table.
3. Takes an instant zero-write fast path when nothing changed (no write transaction opened).
4. Parses only added or modified files in parallel with `rayon`, purges deleted files from every table and FTS index, and refreshes corpus length statistics in one SQLite transaction.
5. Automatically rebuilds the cache if the schema version changes.

**External repos stay clean.** `codefind` writes its SQLite cache to `<root>/.cache/codefind.db` only when `git check-ignore -q .cache/codefind.db` confirms git ignores that path. Otherwise it stores the cache in your OS temp directory as `codefind-<sha1>.db`, keyed by the repository path, so pointing `codefind --root /path/to/repo` at any repo never leaves untracked files behind.

## Why we chose this stack

Every technical choice in `codefind` trades complexity for speed, determinism, and ranking precision:

- **Single Rust binary, zero runtime dependencies.** A Node or Python CLI pays 40 to 150 ms of interpreter startup before touching a file. Compiling to native Rust cuts warm queries to ~15 to 20 ms and lets `rayon` parallelize file statting and AST parsing across CPU cores.
- **Bundled SQLite FTS5 (`rusqlite`) instead of Tantivy or vector embeddings.**
  - No embedding model to download, no API key, no GPU, and 100% deterministic ranking.
  - Bundling SQLite guarantees FTS5 with `contentless_delete=1` everywhere with a small binary and fast compiles.
- **Two contentless FTS5 tables plus a custom per-field BM25F reranker.**
  - SQLite FTS5's built-in `bm25()` length-normalizes over the combined row length. In practice, a long file body drowns out a crisp 15-word file header or exported symbol name (dropping core MRR@10 from `0.851` down to `0.611` in testing).
  - Instead, `codefind` uses two contentless FTS5 tables (`header_fts` and `body_fts`, `contentless_delete=1`, `tokenize="unicode61 tokenchars '_'"`) strictly for fast candidate retrieval, then reranks candidates in Rust with true per-field BM25F:
    - Field weights: `exactSymbol` (4.0), `sentence` (3.0), `path` (2.5), `exactBody` (2.5), `exactHeader` (2.0), `symbols` (2.0), `rest` of header (1.0), plus bounded body stem scoring (0.08) and prefix fallback (0.6).
    - Separate per-field length normalization (`b`) so a verbose header never penalizes a path or symbol match.
- **Identifiers inside string literals stay indexed in `body_fts`.** Queries for SQL locks (`pg_advisory_lock`), session settings (`app.tenant_id`), HTTP headers, or route paths live inside strings, not AST identifier nodes. `tree-sitter` handles exports and imports cleanly, while body tokenization still captures identifiers inside string literals and filters pure numeric and boilerplate noise.
- **Conservative Porter CVC stemmer + Unicode NFD folding.** Inflections like `cancelling` -> `cancel`, `migrating` -> `migrate`, and `sharing` -> `share` match automatically, while Porter's Step 5a CVC guard prevents destructive collisions like `stripe` collapsing into `strip`. Accented text folds cleanly via Unicode NFD mark stripping.
- **`tree-sitter` for multi-language AST extraction.** Regexes miss destructured exports (`export const { a, b } = ...`), CommonJS (`module.exports = { ... }`), Python `__all__`, Go grouped specs, and Swift visibility modifiers. One `LanguageSpec` registry in `src/lang/mod.rs` drives real AST extraction for:
  - **TypeScript and TSX** (`.ts`, `.mts`, `.cts`, `.tsx`)
  - **JavaScript and JSX** (`.js`, `.mjs`, `.cjs`, `.jsx`, including CommonJS)
  - **Rust** (`.rs`, including `pub`, `pub(crate)`, inherent `impl` methods, `#[macro_export]`, `mod`, `use crate::`/`super::`/`self::`)
  - **Python** (`.py`, `.pyi`, including decorators, `__all__`, and leading triple-quoted module docstrings)
  - **Ruby** (`.rb`, `.rake`, `.gemspec`, `.ru`, `.jbuilder`; classes, modules, and constants under their qualified names such as `Courier::Parcel`, public methods, `attr_*` readers, `scope`s, and concern `included` / `class_methods` blocks, honouring `private`, `protected`, `private_class_method`, and `private_constant`; `.erb` templates are indexed by body)
  - **Go** (`.go`, capitalized declarations and grouped specs)
  - **Swift** (`.swift`, `public`/`open` declarations and extensions)
- **Python imports resolve without configuration.** `--near` follows `import a.b`, `from a.b import name`, and relative `from .x import name` to the tracked `.py` / `.pyi` file, including submodule imports (`from pkg import module`), namespace packages, and names a package `__init__.py` re-exports. Absolute imports are tried against the repository root, each directory above the importing file, and their `src/` folders, outermost first, so a project nested inside a monorepo resolves against its own root. A directory that is itself a package is never used as a root, so `import redis` inside a package does not match a sibling `redis.py`. Standard-library and installed packages produce no edge, and dynamic imports (`importlib.import_module`) are not traced.
- **Ruby edges come from constant references, not imports.** A Rails app autoloads, so `--near` treats every reference to a constant another file defines as an edge, resolved through the lexical nesting the way Ruby does (`Parcel` inside `module Courier` finds `Courier::Parcel` first). When several files reopen the same module, the one at the conventional path (`courier/parcel.rb`) wins. A class method called directly on a constant (`Parcel.delayed`) is credited by name, so `--near delayed` lists its callers. Calls on instances (`parcel.charge!`) are not traced, because that needs type information: `--near charge!` only locates the definition.
- **File headers are a progressive enhancement.** `codefind` works out of the box on repositories with zero file headers by indexing paths, `tree-sitter` exports, and bodies, falling back to `exports: foo, bar, baz` for summaries. If a repo adopts short opening header comments whose first sentence explains what the file is for, ranking and `--tree` summaries get sharper automatically.

## Usage

```bash
# Search code and markdown docs (top 10 results by default)
codefind <words...> [--in <path>] [--code | --docs] [--limit <n>] [--full] [--root <dir>] [--cache <path>]

# Trace a file's imports and importers, or a symbol's defining file and callers
codefind --near <file or symbol> [--tests] [--full] [--root <dir>] [--cache <path>]

# Print every file under a folder with its one-line summary
codefind --tree <dir> [--full] [--root <dir>] [--cache <path>]

# Emit opening headers and first sentences as compact JSON
codefind --headers-json [--root <dir>] [--stdin-paths] [paths...]
```

### Examples

Search by domain concept, scoped to a folder:

```bash
$ codefind retry backoff --in src/jobs --code --limit 3
src/jobs/queue.ts
    Persists background jobs in Postgres and retries failed runs with exponential backoff.
    42: const delayMs = computeBackoff(job.attempts, MAX_BACKOFF_MS)
    88: export async function enqueueJob(db: Db, payload: JobPayload)
src/jobs/worker.ts
    Polls pending jobs on a fixed concurrency budget and records attempt outcomes.
    114: await markRetryable(db, job.id, nextRunAt)
```

Trace a symbol's definition and callers (following barrel re-exports and `tsconfig.json` `@/*` aliases):

```bash
$ codefind --near createSession
createSession is defined at src/auth/session.ts:18
src/auth/session.ts
    Mints and verifies signed session cookies with sliding expiration.
  imports (2):
    src/auth/crypto.ts  [signToken, verifyToken]
        HMAC-SHA256 signing and constant-time verification helpers.
    src/db/sessions.ts  [insertSession]
        Reads and revokes session rows in Postgres.
  uses createSession (2, and 3 tests):
    src/routes/login.ts  [createSession]
        Handles password and magic-link sign-in endpoints.
    src/routes/oauth.ts  [createSession]
        Exchanges OAuth callback codes for local sessions.
```

Trace a Ruby class by bare or qualified name (callers come from constant references):

```bash
$ codefind --near Parcel
Parcel is defined at app/models/courier/parcel.rb:4
app/models/courier/parcel.rb
    Tracks one package from pickup to delivery.
  imports (1):
    app/models/application_record.rb  [ApplicationRecord]
        Base class for every model.
  uses Parcel (2, and 1 tests):
    app/models/courier/reroute.rb  [Courier::Parcel, delayed]
        Sends a parcel back out on a different route.
    app/services/route_planner.rb  [Courier::Parcel, build]
        Assigns waiting parcels to drivers.
```

Outline a directory without opening its files:

```bash
$ codefind --tree src/auth
src/auth/crypto.ts
    HMAC-SHA256 signing and constant-time verification helpers.
src/auth/middleware.ts
    Loads the active session cookie onto each authenticated request.
src/auth/session.ts
    Mints and verifies signed session cookies with sliding expiration.
```

Extract opening headers for CI checks or tooling:

```bash
$ codefind --headers-json src/auth/session.ts
[{"path":"src/auth/session.ts","header":"Mints and verifies signed session cookies with sliding expiration.","firstSentence":"Mints and verifies signed session cookies with sliding expiration."}]
```

## Repo-local cache

To store the index inside a repository at `.cache/codefind.db` instead of the OS temp directory, add `.cache/` to that repository's `.gitignore`:

```gitignore
.cache/
```

`codefind` detects that `.cache/codefind.db` is ignored and stores its index there automatically.

## Sample instructions for `AGENTS.md` / `CLAUDE.md`

Copy and paste this into your repository's `AGENTS.md` or `CLAUDE.md` so coding agents reach for `codefind` before running broad `grep` searches or opening files at random:

````markdown
## Find it before writing it

**Before writing any code, search the codebase** to see whether what you need already exists somewhere it belongs better. Start with `codefind` for discovery, symbol lookup, rules, folder outlines, and import graphs (use `Grep` or `rg` only for exact regex or literal matches):

```bash
codefind retry backoff                      # search headers, symbols, bodies, and docs
codefind session --code --in src/auth       # code only, scoped to a folder
codefind --near createSession               # definition, imports, and importers
codefind --tree src/jobs                    # every file in a folder with its summary
```

Pass 2 to 4 domain words or an exact symbol name (`--docs` for markdown rules only, `--full` for whole headers and paragraphs, `--limit <n>` for more hits, `--tests` with `--near` to include test importers). Only open a file for what the result does not already show.
````

If your team also wants to adopt opening file headers for sharper ranking and `--tree` summaries, append this paragraph to the block above:

```markdown
Every source file opens with a header comment whose first sentence says what it is for, standing alone in under 200 characters, and whose rest says the non-obvious reason it is shaped that way. Update a file's header in the same change when adding a module or changing its responsibility.
```

You can enforce that convention in CI with `codefind --headers-json` (which returns `path`, `header`, and `firstSentence` for every tracked file in one fast call).

## Development

```bash
# Run all integration tests
cargo test --release --locked

# Format check and clippy lint (warnings denied)
cargo fmt --check
cargo clippy --release --all-targets --locked -- -D warnings
```

### Adding another language

Language support lives behind one table in `src/lang/mod.rs`:

1. Add the `tree-sitter-<lang>` crate (matching the pinned `tree-sitter` ABI) to `Cargo.toml`.
2. Create `src/lang/<lang>.rs` implementing `extract_exports` and `extract_imports`.
3. Register the extensions and language entry in `SPECS` inside `src/lang/mod.rs`.
4. Add synthetic fixture tests in `tests/lang_test.rs`.

### Releasing

Bump `version` in `Cargo.toml`, commit, then push a matching `vX.Y.Z` tag. The release workflow builds the macOS and static musl Linux binaries, publishes the GitHub Release, updates the Homebrew tap, and publishes the crate to crates.io. A tag that doesn't match `Cargo.toml` fails before anything is released.

crates.io publishing uses [trusted publishing](https://crates.io/docs/trusted-publishing), so no token is stored. It needs a one-time setup: after the crate's first manual `cargo publish`, add `juliocesar/codefind` with workflow `release.yml` under the crate's Trusted Publishing settings on crates.io.

## License

MIT
