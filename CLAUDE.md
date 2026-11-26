## graphify

This project has a knowledge graph at graphify-out/ with god nodes, community structure, and cross-file relationships.

Rules:
- When graphify-out/graph.json exists, run `graphify query "<question>"` before your first grep, search or source-file read for a codebase question, and put this rule in every subagent prompt that explores code. Read raw files only for lines the graph or an earlier read already located. Use `graphify path "<A>" "<B>"` for relationships and `graphify explain "<concept>"` for focused concepts. When the answer is under a Markdown heading, `graphify section "<heading>"` prints that section's text, so the .md need not be opened. These return a scoped subgraph, usually much smaller than GRAPH_REPORT.md or raw grep output.
- If graphify-out/wiki/index.md exists, use it for broad navigation instead of raw source browsing.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when query/path/explain do not surface enough context.
- After modifying code, run `nice -n 19 graphify update .` to keep the graph current (AST-only, no API cost).
- A committed graphify-out/graph.json is rewritten whole on every build, so a large diff to it in a pull request is expected. Do not flag it as churn or suggest skipping the graph rebuild or its hooks.

## Web UI: UI SDK with the shadcn look (non-negotiable)

Owner rule for every developer (2026-11-21, widened 2026-11-26). Full recipe: blueprints `DESIGN_SKILLS.md` § UI SDK
(https://github.com/Radiance-Philippines/blueprints/blob/main/DESIGN_SKILLS.md).

- Every web component's behavior (keyboard, focus, selection, dismissal, popups, drag and drop, ARIA) comes from
  UI SDK (https://github.com/vercel-labs/ui): `@ui-sdk/core` plus the adapter for the stack (`@ui-sdk/react`,
  `@ui-sdk/vue`, `@ui-sdk/svelte`, `@ui-sdk/solid`, or `@ui-sdk/web` web components for Blade, PHP and plain HTML).
  Load the `ui-sdk` skill before building one; install packages on ribs02.
- New components and new screens use it. Existing shadcn/Radix parts move over when their screen is touched.
- Backend and admin panels keep the shadcn look: import `@ui-sdk/core/web.css` as `layer(components)` after Tailwind,
  map the `--ui-*` tokens to shadcn's variables (`--ui-background: var(--background)`, `--ui-primary: var(--primary)`,
  `--ui-border: var(--border)`, `--ui-ring: var(--ring)`, `--ui-radius: var(--radius)`, and the rest), style each
  `data-slot` part with the shadcn component's Tailwind classes, and render lucide icons as `<svg>`. A panel moved
  from shadcn screenshots the same at rest on laptop, tablet and phone; only behavior changes.
- Public pages keep their own design on top of UI SDK behavior.
- House rules still apply: a leading icon on every button, input hints (FORMS_BLUEPRINT.md), every UI state,
  reduced motion.
