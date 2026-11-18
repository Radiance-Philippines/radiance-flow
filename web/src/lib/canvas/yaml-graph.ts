/*
 * The canvas editor's model: a pipeline's YAML is the one source of truth, the graph is read from it and every
 * edit is written back through the `yaml` package's Document API, so comments, key order, quoting and the keys the
 * canvas doesn't know (payload, unique, heavy, priority, params, on, outputs …) survive (docs/STEPS.md §1, §4).
 *
 * A step is exactly one of `job`, `run` (script) or `uses` (a compiled common step). Positions are not in the YAML
 * (the server refuses unknown keys); the editor keeps them beside it.
 */
import {
    type Document,
    isMap,
    isScalar,
    isSeq,
    LineCounter,
    parseDocument,
    Scalar,
    YAMLMap,
    YAMLSeq,
} from 'yaml';

export const SHELLS = ['bash', 'deno', 'lua'] as const;
export type Shell = (typeof SHELLS)[number];

export const COMMON_STEPS = [
    'checkout',
    'tar',
    'sha256',
    'release',
    'http',
    'wait-http',
] as const;
export type CommonStep = (typeof COMMON_STEPS)[number];

export const WHENS = ['success', 'failure', 'always'] as const;
export type When = (typeof WHENS)[number];

export type StepKind = 'job' | 'script' | 'uses';

export type Entry = { key: string; value: string };

/** What a step has in the YAML, flattened for the side panel. Empty string / false means "not set". */
export type StepFields = {
    id: string;
    kind: StepKind;
    job: string;
    uses: string;
    run: string;
    shell: string;
    queue: string;
    runsOn: string[];
    with: Entry[];
    env: Entry[];
    network: boolean;
    timeout: string;
    retries: string;
    when: string;
    continueOnError: boolean;
    approval: boolean;
    matrix: Entry[];
    needs: string[];
};

/** What the palette can drop */
export type NewStep =
    /** a ready-made job (from a runner): `job` and, when known, its queue and runner labels are filled in */
    | { type: 'job'; job?: string; queue?: string; runsOn?: string[] }
    | { type: 'script'; shell: Shell }
    | { type: 'uses'; name: string };

export const STEP_ID = /^[a-z0-9_-]{1,64}$/;

export class CanvasYamlError extends Error {
    constructor(message: string) {
        super(message);
        this.name = 'CanvasYamlError';
    }
}

/** The order keys are written in when the canvas adds one (an existing key keeps its place) */
const ORDER = [
    'needs',
    'job',
    'uses',
    'run',
    'shell',
    'queue',
    'runs_on',
    'network',
    'matrix',
    'with',
    'env',
    'payload',
    'retries',
    'timeout',
    'unique',
    'heavy',
    'priority',
    'when',
    'continue_on_error',
    'approval',
];

const rank = (key: string): number => {
    const i = ORDER.indexOf(key);

    return i === -1 ? ORDER.indexOf('payload') : i;
};

/* ---------------------------------------------------------------------------------------------------- reading */

const text = (node: unknown): string => {
    if (node === null || node === undefined) {
        return '';
    }

    if (isScalar(node)) {
        return node.value === null || node.value === undefined
            ? ''
            : String(node.value);
    }

    if (typeof node === 'object' && 'toJSON' in node) {
        return JSON.stringify((node as { toJSON: () => unknown }).toJSON());
    }

    return String(node);
};

const flag = (node: unknown): boolean =>
    isScalar(node) && (node.value === true || node.value === 'true');

const entries = (node: unknown): Entry[] => {
    if (!isMap(node)) {
        return [];
    }

    return node.items.map((p) => ({
        key: text(p.key),
        value: isSeq(p.value)
            ? p.value.items.map((i) => text(i)).join(', ')
            : text(p.value),
    }));
};

const list = (node: unknown): string[] => {
    if (isSeq(node)) {
        return node.items.map((i) => text(i));
    }

    return isScalar(node) && text(node) !== '' ? [text(node)] : [];
};

export type Parsed =
    | { ok: true; doc: Document.Parsed; steps: StepFields[] }
    | { ok: false; error: string };

function stepsOf(doc: Document): YAMLMap | null {
    const node = doc.get('steps', true);

    return isMap(node) ? node : null;
}

export function readStep(id: string, node: unknown): StepFields {
    const m = isMap(node) ? node : new YAMLMap();
    const has = (k: string) => m.has(k);
    const get = (k: string) => m.get(k, true);

    return {
        id,
        kind: has('uses') ? 'uses' : has('run') ? 'script' : 'job',
        job: text(get('job')),
        uses: text(get('uses')),
        run: text(get('run')),
        shell: text(get('shell')),
        queue: text(get('queue')),
        runsOn: list(get('runs_on')),
        with: entries(get('with')),
        env: entries(get('env')),
        network: flag(get('network')),
        timeout: text(get('timeout')),
        retries: text(get('retries')),
        when: text(get('when')),
        continueOnError: flag(get('continue_on_error')),
        approval: flag(get('approval')),
        matrix: entries(get('matrix')),
        needs: list(get('needs')),
    };
}

/** Parse YAML text into steps. A syntax error (or a document that is not a map) is reported, never thrown. */
export function parseSteps(yaml: string): Parsed {
    const doc = parseDocument(yaml);

    if (doc.errors.length > 0) {
        return { ok: false, error: doc.errors[0].message.split('\n')[0] };
    }

    if (doc.contents === null) {
        return { ok: true, doc, steps: [] };
    }

    if (!isMap(doc.contents)) {
        return { ok: false, error: 'The YAML is not a mapping (name, steps …).' };
    }

    const steps = stepsOf(doc);

    return {
        ok: true,
        doc,
        steps: steps
            ? steps.items.map((p) => readStep(text(p.key), p.value))
            : [],
    };
}

/* ---------------------------------------------------------------------------------------------------- writing */

/** Parse, change, print. Throws CanvasYamlError when the text does not parse. */
function edit(
    yaml: string,
    change: (doc: Document, steps: YAMLMap) => void,
): string {
    const doc: Document = parseDocument(yaml);

    if (doc.errors.length > 0) {
        throw new CanvasYamlError(doc.errors[0].message.split('\n')[0]);
    }

    if (doc.contents === null) {
        doc.contents = doc.createNode({}) as YAMLMap;
    }

    if (!isMap(doc.contents)) {
        throw new CanvasYamlError('The YAML is not a mapping.');
    }

    let steps = stepsOf(doc);

    if (!steps) {
        steps = doc.createNode({}) as YAMLMap;
        doc.set('steps', steps);
    }

    const before = doc.toString();

    change(doc, steps);

    const after = doc.toString();

    // nothing really changed: hand back the text as it was (the printer normalises spacing)
    return after === before ? yaml : after;
}

function stepMap(steps: YAMLMap, id: string): YAMLMap {
    const node = steps.get(id, true);

    if (!isMap(node)) {
        throw new CanvasYamlError(`There is no step ${id}.`);
    }

    return node;
}

function insertKey(doc: Document, map: YAMLMap, key: string, value: unknown) {
    const at = map.items.findIndex((p) => rank(text(p.key)) > rank(key));
    const pair = doc.createPair(key, value);

    if (at === -1) {
        map.items.push(pair);
    } else {
        map.items.splice(at, 0, pair);
    }
}

function putScalar(doc: Document, map: YAMLMap, key: string, value: unknown) {
    const old = map.get(key, true);

    if (isScalar(old)) {
        old.value = value;

        return;
    }

    if (map.has(key)) {
        map.set(key, value);

        return;
    }

    insertKey(doc, map, key, value);
}

/** Set a key, or take it out when `value` is empty/false/undefined (the field is "not set") */
function setOptional(
    doc: Document,
    map: YAMLMap,
    key: string,
    value: string | boolean | number | undefined,
) {
    if (value === undefined || value === '' || value === false) {
        map.delete(key);

        return;
    }

    putScalar(doc, map, key, value);
}

function setNumber(doc: Document, map: YAMLMap, key: string, value: string) {
    const n = Number(value);

    if (value.trim() === '') {
        map.delete(key);
    } else if (Number.isFinite(n) && /^-?\d+$/.test(value.trim())) {
        putScalar(doc, map, key, n);
    } else {
        // not a number yet (or ever): keep the text so the validator can say so
        putScalar(doc, map, key, value);
    }
}

function setRun(doc: Document, map: YAMLMap, value: string) {
    const old = map.get('run', true);
    const multi = value.includes('\n');

    if (isScalar(old)) {
        old.value = value;

        if (multi && (old.type === 'PLAIN' || old.type === undefined)) {
            old.type = Scalar.BLOCK_LITERAL;
        }

        return;
    }

    const node = new Scalar(value);

    if (multi) {
        node.type = Scalar.BLOCK_LITERAL;
    }

    if (map.has('run')) {
        map.set('run', node);
    } else {
        insertKey(doc, map, 'run', node);
    }
}

function setList(doc: Document, map: YAMLMap, key: string, values: string[]) {
    const clean = values.map((v) => v.trim()).filter(Boolean);

    if (clean.length === 0) {
        map.delete(key);

        return;
    }

    const old = map.get(key, true);

    if (isSeq(old)) {
        old.items = clean.map((v) => doc.createNode(v));

        return;
    }

    const seq = doc.createNode(clean) as YAMLSeq;
    seq.flow = true;

    if (map.has(key)) {
        map.set(key, seq);
    } else {
        insertKey(doc, map, key, seq);
    }
}

/** `with` / `env`: keep the pairs that did not change (and their comments), add, change and drop the rest */
function syncMap(
    doc: Document,
    map: YAMLMap,
    key: string,
    rows: Entry[],
    asMatrix = false,
) {
    const wanted = new Map<string, string>();

    for (const r of rows) {
        if (r.key.trim() !== '') {
            wanted.set(r.key.trim(), r.value);
        }
    }

    if (wanted.size === 0) {
        map.delete(key);

        return;
    }

    let node: unknown = map.get(key, true);

    if (!isMap(node)) {
        node = doc.createNode({}) as YAMLMap;

        if (map.has(key)) {
            map.set(key, node);
        } else {
            insertKey(doc, map, key, node);
        }
    }

    const target = node as YAMLMap;

    target.items = target.items.filter((p) => wanted.has(text(p.key)));

    for (const [k, v] of wanted) {
        const have = target.items.find((p) => text(p.key) === k);
        const make = () => (asMatrix ? matrixNode(doc, v) : v);

        if (!have) {
            target.items.push(doc.createPair(k, make()));
        } else if (asMatrix) {
            const now = isSeq(have.value)
                ? have.value.items.map((i) => text(i)).join(', ')
                : text(have.value);

            if (now !== v) {
                have.value = make();
            }
        } else if (text(have.value) !== v || !isScalar(have.value)) {
            if (isScalar(have.value)) {
                have.value.value = v;
            } else {
                have.value = doc.createNode(v);
            }
        }
    }
}

/** A matrix source: a single `${{ expr }}` stays text, anything else is a literal list "a, b, c" */
function matrixNode(doc: Document, v: string): unknown {
    if (v.trim().startsWith('${{')) {
        return v.trim();
    }

    const seq = doc.createNode(
        v
            .split(',')
            .map((s) => s.trim())
            .filter(Boolean),
    ) as YAMLSeq;
    seq.flow = true;

    return seq;
}

export type Patch = Partial<Omit<StepFields, 'id' | 'kind' | 'needs'>>;

/** Write the fields that are in `patch`; the rest of the step is left exactly as it was */
export function updateStep(yaml: string, id: string, patch: Patch): string {
    return edit(yaml, (doc, steps) => {
        const m = stepMap(steps, id);
        const has = <K extends keyof Patch>(k: K) => k in patch;

        if (has('job')) setOptionalAlways(doc, m, 'job', patch.job ?? '');
        if (has('uses')) setOptionalAlways(doc, m, 'uses', patch.uses ?? '');
        if (has('run')) setRun(doc, m, patch.run ?? '');
        if (has('shell')) setOptional(doc, m, 'shell', patch.shell);
        if (has('queue')) setOptional(doc, m, 'queue', patch.queue?.trim());
        if (has('runsOn')) setList(doc, m, 'runs_on', patch.runsOn ?? []);
        if (has('with')) syncMap(doc, m, 'with', patch.with ?? []);
        if (has('env')) syncMap(doc, m, 'env', patch.env ?? []);
        if (has('network')) setOptional(doc, m, 'network', patch.network);
        if (has('timeout')) setNumber(doc, m, 'timeout', patch.timeout ?? '');
        if (has('retries')) setNumber(doc, m, 'retries', patch.retries ?? '');
        if (has('when')) {
            setOptional(
                doc,
                m,
                'when',
                patch.when === 'success' ? '' : patch.when,
            );
        }
        if (has('continueOnError')) {
            setOptional(doc, m, 'continue_on_error', patch.continueOnError);
        }
        if (has('approval')) setOptional(doc, m, 'approval', patch.approval);
        if (has('matrix')) syncMap(doc, m, 'matrix', patch.matrix ?? [], true);
    });
}

/** `job` and `uses` are the step's kind: an empty one stays in the YAML as "" so the validator names it */
function setOptionalAlways(
    doc: Document,
    map: YAMLMap,
    key: string,
    value: string,
) {
    putScalar(doc, map, key, value);
}

const SKELETON: Record<CommonStep, Entry[]> = {
    checkout: [
        { key: 'repo', value: '${{ source.repo }}' },
        { key: 'sha', value: '${{ source.sha }}' },
    ],
    tar: [
        { key: 'dir', value: 'build' },
        { key: 'out', value: 'out.tar.gz' },
    ],
    sha256: [{ key: 'files', value: '*.tar.gz' }],
    release: [
        { key: 'repo', value: '${{ source.repo }}' },
        { key: 'tag', value: '' },
        { key: 'files', value: '*.tar.gz' },
    ],
    http: [
        { key: 'method', value: 'GET' },
        { key: 'url', value: '' },
        { key: 'expect', value: '200' },
    ],
    'wait-http': [
        { key: 'url', value: '' },
        { key: 'expect', value: '200' },
        { key: 'timeout', value: '120' },
    ],
};

const TOKEN_STEPS: string[] = ['checkout', 'release'];

/** `posv3.snapshot` → `snapshot`: the last part of a job's name */
export const jobBaseId = (job: string): string =>
    job.split(/[.:/]/).filter(Boolean).pop() ?? 'job';

const baseId = (s: NewStep): string =>
    s.type === 'job' ? (s.job ? jobBaseId(s.job) : 'job') : s.type === 'script' ? 'script' : s.name;

/** The first free id: `checkout`, `checkout-2`, … */
export function freeId(taken: string[], base: string): string {
    const clean =
        base.toLowerCase().replace(/[^a-z0-9_-]/g, '-').slice(0, 60) || 'step';

    if (!taken.includes(clean)) {
        return clean;
    }

    for (let i = 2; ; i++) {
        if (!taken.includes(`${clean}-${i}`)) {
            return `${clean}-${i}`;
        }
    }
}

/** A new step of this kind, with the keys that kind needs; `needs` joins it to the steps it follows */
export function addStep(
    yaml: string,
    spec: NewStep,
    needs: string[] = [],
): { yaml: string; id: string } {
    let id = '';
    const out = edit(yaml, (doc, steps) => {
        id = freeId(
            steps.items.map((p) => text(p.key)),
            baseId(spec),
        );
        const m = doc.createNode({}) as YAMLMap;

        if (needs.length > 0) {
            const seq = doc.createNode(needs) as YAMLSeq;
            seq.flow = true;
            m.items.push(doc.createPair('needs', seq));
        }

        if (spec.type === 'job') {
            m.items.push(doc.createPair('job', spec.job ?? ''));

            if (spec.queue) {
                m.items.push(doc.createPair('queue', spec.queue));
            }

            if (spec.runsOn && spec.runsOn.length > 0) {
                setList(doc, m, 'runs_on', spec.runsOn);
            }
        } else if (spec.type === 'script') {
            if (spec.shell !== 'bash') {
                m.items.push(doc.createPair('shell', spec.shell));
            }

            const script = new Scalar(
                spec.shell === 'lua'
                    ? 'print("hello")\n'
                    : spec.shell === 'deno'
                      ? 'console.log("hello");\n'
                      : 'echo "hello"\n',
            );
            script.type = Scalar.BLOCK_LITERAL;
            m.items.push(doc.createPair('run', script));
        } else {
            m.items.push(doc.createPair('uses', spec.name));
        }

        steps.items.push(doc.createPair(id, m));

        if (spec.type === 'uses') {
            const rows = SKELETON[spec.name as CommonStep] ?? [];

            syncMap(doc, m, 'with', rows);

            if (TOKEN_STEPS.includes(spec.name)) {
                syncMap(doc, m, 'env', [
                    { key: 'GITHUB_TOKEN', value: '${{ secrets.github }}' },
                ]);
            }

            if (spec.name === 'http' || spec.name === 'wait-http') {
                setOptional(doc, m, 'network', true);
            }

            if (spec.name === 'checkout' || spec.name === 'release') {
                setOptional(doc, m, 'network', true);
            }
        }
    });

    return { yaml: out, id };
}

export function removeStep(yaml: string, id: string): string {
    return edit(yaml, (_doc, steps) => {
        steps.delete(id);

        for (const p of steps.items) {
            if (isMap(p.value)) {
                dropNeed(p.value, id);
            }
        }
    });
}

function dropNeed(step: YAMLMap, id: string) {
    const needs = step.get('needs', true);

    if (isSeq(needs)) {
        needs.items = needs.items.filter((i) => text(i) !== id);

        if (needs.items.length === 0) {
            step.delete('needs');
        }
    } else if (isScalar(needs) && text(needs) === id) {
        step.delete('needs');
    }
}

/** Would `from → to` (to needs from) close a loop? True when `from` already depends on `to`, or they are the same. */
export function wouldCycle(
    steps: Pick<StepFields, 'id' | 'needs'>[],
    from: string,
    to: string,
): boolean {
    if (from === to) {
        return true;
    }

    const needs = new Map(steps.map((s) => [s.id, s.needs]));
    const seen = new Set<string>();
    const walk = (id: string): boolean => {
        if (id === to) {
            return true;
        }

        if (seen.has(id)) {
            return false;
        }

        seen.add(id);

        return (needs.get(id) ?? []).some(walk);
    };

    return walk(from);
}

/** Drawing an edge `from → to`: `to` now needs `from` */
export function addEdge(yaml: string, from: string, to: string): string {
    return edit(yaml, (doc, steps) => {
        const m = stepMap(steps, to);
        const needs = m.get('needs', true);

        if (isSeq(needs)) {
            if (!needs.items.some((i) => text(i) === from)) {
                needs.items.push(doc.createNode(from));
            }

            return;
        }

        const have = list(needs);

        if (have.includes(from)) {
            return;
        }

        const seq = doc.createNode([...have, from]) as YAMLSeq;
        seq.flow = true;

        if (m.has('needs')) {
            m.set('needs', seq);
        } else {
            insertKey(doc, m, 'needs', seq);
        }
    });
}

/** Deleting the edge `from → to` */
export function removeEdge(yaml: string, from: string, to: string): string {
    return edit(yaml, (_doc, steps) => {
        dropNeed(stepMap(steps, to), from);
    });
}

/** A new id for a step; the steps that need it and `steps.<id>.` in expressions follow it */
export function renameStep(yaml: string, id: string, next: string): string {
    if (id === next) {
        return yaml;
    }

    return edit(yaml, (doc, steps) => {
        if (!STEP_ID.test(next)) {
            throw new CanvasYamlError(
                'An id is lower-case letters, digits, - and _ (up to 64).',
            );
        }

        if (steps.has(next)) {
            throw new CanvasYamlError(`There is already a step ${next}.`);
        }

        const pair = steps.items.find((p) => text(p.key) === id);

        if (!pair) {
            throw new CanvasYamlError(`There is no step ${id}.`);
        }

        if (isScalar(pair.key)) {
            pair.key.value = next;
        } else {
            pair.key = doc.createNode(next);
        }

        const ref = new RegExp(`(steps\\.)${id.replace(/[-]/g, '\\-')}(?![A-Za-z0-9_-])`, 'g');

        for (const p of steps.items) {
            if (!isMap(p.value)) {
                continue;
            }

            const needs = p.value.get('needs', true);

            if (isSeq(needs)) {
                for (const i of needs.items) {
                    if (isScalar(i) && i.value === id) {
                        i.value = next;
                    }
                }
            } else if (isScalar(needs) && needs.value === id) {
                needs.value = next;
            }

            // `${{ steps.<id>.outputs.x }}` in with, env, matrix and the other texts of the steps
            for (const key of ['with', 'env', 'matrix']) {
                const section = p.value.get(key, true);

                if (!isMap(section)) {
                    continue;
                }

                for (const q of section.items) {
                    if (isScalar(q.value) && typeof q.value.value === 'string') {
                        q.value.value = q.value.value.replace(
                            ref,
                            `$1${next}`,
                        );
                    }
                }
            }
        }
    });
}

/* ---------------------------------------------------------------------------------------------------- lines */

/** Which lines (1-based, inclusive) of the YAML each step takes, for mapping "line 12: …" errors to a step */
export function stepLines(
    yaml: string,
): Record<string, { from: number; to: number }> {
    const lc = new LineCounter();
    const doc = parseDocument(yaml, { lineCounter: lc });
    const steps = stepsOf(doc);
    const out: Record<string, { from: number; to: number }> = {};

    if (!steps) {
        return out;
    }

    steps.items.forEach((p, i) => {
        const start = isScalar(p.key) && p.key.range ? p.key.range[0] : 0;
        const next = steps.items[i + 1];
        const nextStart =
            next && isScalar(next.key) && next.key.range
                ? next.key.range[0]
                : null;
        const range = (p.value as { range?: [number, number, number] } | null)
            ?.range;
        const valueEnd = range ? range[1] : start;
        const end = nextStart !== null ? nextStart - 1 : valueEnd;

        out[text(p.key)] = {
            from: lc.linePos(start).line,
            to: Math.max(lc.linePos(start).line, lc.linePos(Math.max(end, start)).line),
        };
    });

    return out;
}
