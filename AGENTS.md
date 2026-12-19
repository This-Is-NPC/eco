# Agent instructions

## Scope and context

- Apply each rule proportionally to the request, affected files, and risk; perform steps and create artifacts only when they add value.
- Start from `README.md` and follow links relevant to the task; run environment setup only when the task needs that environment.
- Write all code, comments, documentation (`README.md`, `docs/`), task descriptions, and commits in English. Interface text lives in `overlay/Eco/Core/i18n/*.json` across all supported locales (verified by `tests/i18n.rs`).
- Continue authorized work through implementation and verification. Resolve routine choices independently; ask only when missing information changes scope or outcome.

## Development

- Keep changes focused on the request and preserve unrelated user changes.
- Prefer simple solutions and one implementation per behavior; remove dead code, imports, files, and obsolete paths. Complete replacements across callers and docs; add abstractions only when concrete uses justify them.
- Value performance gains even when small; measure when evidence is needed.
- Keep inline comments short (constraints, intent, non-obvious behavior); put extended guides in `docs/`.

## Workflow and verification

- Match checks to risk: start with the narrowest useful check and broaden as integration impact warrants. Batch related edits before running checks; rerun only when new edits, failures, or open concerns require it.
- **Text changes:** verify accuracy, structure, links, and any documentation tooling or generated outputs.
- **Behavior changes:** exercise affected paths; add regression tests that fail on the original defect when useful; use mutation checks or benchmarks when evidence is needed.
- **Experiments:** evaluate alternatives with the smallest working demo, then apply production verification on integration.
- Wait on observable state, output, or signals with timeouts bounding failure (never fixed sleeps).
- Isolate checks from user settings, accounts, files, or running services using disposable environments and synthetic fixtures. Clean up temporary processes, sessions, sockets, and files even after failure.

## Tooling and scripts

- Keep `mise` as the entry point for project commands and pinned tools; install tools only when required and missing; reuse existing tasks.
- Put task implementations in `scripts/` (shebang, single responsibility, idempotent). Declare tasks in `mise.toml` (description, deps, env, args, inputs, outputs), composing existing tasks/scripts. Share one implementation across mise, hooks, and other callers.

## Documentation

- **Document the present state only.** Git holds history. Never write decision logs, changelogs, migration narratives ("previously X, now Y"), removed features/components, or past version notes into docs. When behavior changes, rewrite the section to state how the system works now and delete obsolete text, gaps, and images.
- Write for someone using the project, one question at a time: short concrete sentences, verified facts, and real command output. Mark placeholders and distinguish observed behavior, measurements, and inference.
- Update documentation alongside the behavior it describes, follow existing page names, and keep links, anchors, and images valid.

### Structure

| Path | Role and scope (present state only) |
| --- | --- |
| `README.md` | Front door: purpose, released install, first steps, concepts, interface, requirements, platform/provider limits, license, links to `docs/`, `docs/gaps.md`, and `docs/CONTRIBUTING.md`. |
| `docs/README.md` | Reading-order map: one-line question per page and a short recommended path. |
| `docs/screens.md` | End-user screen tour in order of use: controls, navigation, and captures. |
| `docs/how-to-*.md` | One practical question per page; state prereqs, numbered steps with expected results, troubleshooting, and links to existing/next guides. |
| `docs/cli.md` | Generated CLI reference (`mise run cli:gen`, verified by `mise run cli:check`). |
| `docs/benchmarks.md` | Current measurements (latency, diarization, STT, memory) and coverage notes. |
| `docs/i18n.md` | Interface translation packs (`overlay/Eco/Core/i18n/*.json`) and key rules. |
| `docs/gaps.md` | Single register of currently open architecture gaps and known defects (see below). |
| `docs/CONTRIBUTING.md` | Running from source, dev/build workflow, checks, and doc sync rules. |
| `docs/design.md` | Current system overview for contributors: model, components, principles, packaging, constraints, and current measurements (stable numbered section IDs). State how it works now—never a history of past decisions. |
| `docs/design-system.md` | Current UI tokens and component rules defined by the app vs taken from the UI library. |
| `docs/wireframes.md` | Normative current screen archetypes, layout regions (`R1`–`R6`), scroll/action rules, and UI component bindings. |
| `docs/internal/architecture.md` | Current architectural style (with citation), declared roles, module-to-role map, contexts, ports, composers, events, locks, and how to add a resource. |
| `docs/internal/data-model.md` | Current entities, ownership, and invariants. |
| `docs/internal/requirements.md` | Requirements catalog (`FR`, `NFR`, `BR`) with enforcement and test links (see below). |
| `docs/internal/use-cases/` | UML use cases, Mermaid sequence diagrams, and `dirty` frontmatter (see below). |

**Images:** use captures when they clarify graphical behavior; generate from synthetic data, inspect output, store under `docs/img/`, update affected images, and record source/generation method for reproducibility.

### Architecture, requirements, use cases, and gaps (`docs/internal/` & `docs/gaps.md`)

1. **Architecture (`docs/internal/architecture.md`):** names the architectural style with its reference, lists its roles, and maps current modules to those roles.
2. **Requirements (`docs/internal/requirements.md`):** stable IDs — `FR-<area>-NN`, `NFR-NN` (category: security, privacy, isolation, performance, accessibility, localization, configurability, auditability), `BR-<area>-NN`. One testable sentence each, naming where it is enforced and its test (or none). Source only from owner words or a cited standard; never invent.
3. **Use cases (`docs/internal/use-cases/`):** one file per group plus `README.md` (actors and groups). UML fields: `UC-<group>-NN`, name, primary/secondary actors, goal, level, trigger, preconditions, numbered main success scenario, step-numbered extensions, postconditions, and requirement IDs. Every FR/BR traces to a UC (or is marked cross-cutting).
4. **Sequence diagrams:** one Mermaid full-lifecycle diagram per UC. Lanes are only the declared architecture roles in reference order; place real modules in their role lane with exact function names. Use `alt` (refusals), `opt` (optional), `critical` (locked tx), `loop` (repetition), and async arrows (events).
5. **Gaps (`docs/gaps.md` only):** stable ID `G-NN`, kind (architecture gap: missing role / merged roles / wrong layer; or defect: symptom, workaround, evidence), code location, affected UC/requirement IDs, and required state. No gap notes/tables in UC docs; no accepted gaps or check exceptions. Intended owner limits become requirements and close the gap (describing current code is not a decision). Delete closed gaps immediately.
6. **Dirty flags:** each UC file opens with YAML frontmatter `use_cases: {UC-<group>-NN: {dirty: true|false}}`, dirty iff named by an open gap.
7. **E2E tests:** every UC user flow has a user-driven E2E test; fixtures use user paths and never bypass behavior under test.
8. **Verification:** `mise run usecases-check` validates frontmatter, gap IDs, dirty flags, and diagram rendering. The `pre-push` hook blocks push while any UC is dirty or checks fail (override needs `--no-verify`). Code commits update requirements, UCs, diagrams, gaps, and dirty flags in the same commit.

### New requests

Analyze every request against `docs/internal/` and `docs/gaps.md` before implementing (these documents are the lifecycle; keep no separate changelog):

1. Read touched UCs, requirements, gaps, and architecture roles.
2. State impact (changed/added requirements, UCs, diagrams) and conflicts; resolve conflicts with the owner before building.
3. Record new/changed requirements and UCs, register missing behavior in `docs/gaps.md`, and mark affected UCs dirty.
4. Implement to close those gaps, update diagrams to the architecture lanes, delete closed gaps, and mark UCs clean.

## Delivery, commits, and pull requests

- Report what changed, verification results, material limitations, and any check not completed at the end of the work; do not report or pause commit by commit.
- Inspect the working tree and staged diff, group commits by intent, and stage specific paths/hunks non-interactively while preserving unrelated work.
- Use Conventional Commits: `type(scope): subject` (English imperative, ≤50 chars, lowercase after `:`, no trailing period; `!` + `BREAKING CHANGE:` footer). Explain non-obvious reasons in the body.
- Keep authorship strictly human: zero AI/agent attribution anywhere in commits or PR titles/descriptions (no trailers, signatures, badges, credits, generated-by links, `Co-Authored-By` naming agents/models, or `Generated with`).
- Agents may run `git push` whenever authorized by the human (either for a specific push or as standing authorization for the current work), without pausing to report each commit or push. Never infer permission for another remote, force-push, tags, or deployment—each requires explicit authorization.
