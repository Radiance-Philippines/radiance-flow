import { describe, expect, it } from 'vitest';
import { arrange } from './layout';
import { mapErrors, withoutLine } from './validation';
import {
    addEdge,
    addStep,
    CanvasYamlError,
    COMMON_STEPS,
    parseSteps,
    removeEdge,
    removeStep,
    renameStep,
    SHELLS,
    stepLines,
    updateStep,
    wouldCycle,
} from './yaml-graph';

const SRC = `# the nightly site build
name: site # keep this name
description: "Build and ship"
params:
  site: { type: string, default: "main" }
steps:
  # fetch the code first
  checkout:
    uses: checkout # a compiled common step
    queue: ribs
    runs_on: [ ribs02 ]
    with: { repo: "\${{ source.repo }}", sha: "\${{ source.sha }}" }
    env: { GITHUB_TOKEN: "\${{ secrets.github }}" }
    network: true
  build:
    needs: [ checkout ]
    shell: bash
    network: true
    env: { SITE: "\${{ params.site }}" }
    run: |
      npm ci && npm run build
      echo "files=3" >> "$FLOW_OUTPUT"
    unique: "build-1" # unknown to the canvas, kept
  shops:
    job: posv3.shops.list
    queue: posv3
    retries: 3
    timeout: 120
    when: always
    continue_on_error: true
  snapshot:
    needs: [ shops, build ]
    job: posv3.snapshot
    matrix:
      shop: \${{ steps.shops.outputs.shops }}
      day: [ mon, tue ]
    with: { shop: "\${{ matrix.shop }}" }
  deploy:
    needs: [ snapshot ]
    job: posv3.deploy
    approval: true
`;

function ok(yaml: string) {
    const p = parseSteps(yaml);

    if (!p.ok) {
        throw new Error(p.error);
    }

    return p.steps;
}

describe('reading the YAML', () => {
    it('tells job, script and uses steps apart, with every field', () => {
        const steps = ok(SRC);

        expect(steps.map((s) => [s.id, s.kind])).toEqual([
            ['checkout', 'uses'],
            ['build', 'script'],
            ['shops', 'job'],
            ['snapshot', 'job'],
            ['deploy', 'job'],
        ]);

        const checkout = steps[0];
        expect(checkout.uses).toBe('checkout');
        expect(checkout.runsOn).toEqual(['ribs02']);
        expect(checkout.with).toEqual([
            { key: 'repo', value: '${{ source.repo }}' },
            { key: 'sha', value: '${{ source.sha }}' },
        ]);
        expect(checkout.env[0].key).toBe('GITHUB_TOKEN');
        expect(checkout.network).toBe(true);

        const build = steps[1];
        expect(build.shell).toBe('bash');
        expect(build.run).toBe(
            'npm ci && npm run build\necho "files=3" >> "$FLOW_OUTPUT"\n',
        );
        expect(build.needs).toEqual(['checkout']);

        const shops = steps[2];
        expect([shops.retries, shops.timeout, shops.when]).toEqual([
            '3',
            '120',
            'always',
        ]);
        expect(shops.continueOnError).toBe(true);

        expect(steps[3].matrix).toEqual([
            { key: 'shop', value: '${{ steps.shops.outputs.shops }}' },
            { key: 'day', value: 'mon, tue' },
        ]);
        expect(steps[4].approval).toBe(true);
    });

    it('reports a syntax error instead of throwing, and nothing is a step in an empty file', () => {
        const bad = parseSteps('steps:\n  a: { job: x\n');
        expect(bad.ok).toBe(false);
        expect(parseSteps('').ok).toBe(true);
        expect(ok('')).toEqual([]);
        expect(parseSteps('- a\n- b\n').ok).toBe(false);
        expect(() => addStep('steps: [', { type: 'job' })).toThrow(
            CanvasYamlError,
        );
    });
});

describe('round trip: an edit leaves the rest of the YAML as it was', () => {
    it('changes nothing when the same value is written back', () => {
        const steps = ok(SRC);
        let y = SRC;

        for (const s of steps) {
            y = updateStep(y, s.id, {
                queue: s.queue,
                runsOn: s.runsOn,
                with: s.with,
                env: s.env,
                matrix: s.matrix,
                network: s.network,
                timeout: s.timeout,
                retries: s.retries,
                approval: s.approval,
                continueOnError: s.continueOnError,
                when: s.when === '' ? 'success' : s.when,
            });
        }

        expect(y).toBe(SRC);
    });

    it('keeps comments, key order and unknown keys through every kind of edit', () => {
        let y = updateStep(SRC, 'shops', { queue: 'ribs', retries: '5' });
        y = updateStep(y, 'build', { run: 'make\nmake test\n', shell: 'deno' });
        y = updateStep(y, 'checkout', { with: [{ key: 'repo', value: 'x/y' }] });
        y = addEdge(y, 'shops', 'deploy');

        for (const kept of [
            '# the nightly site build',
            'name: site # keep this name',
            '# fetch the code first',
            'uses: checkout # a compiled common step',
            'unique: "build-1" # unknown to the canvas, kept',
            'params:',
            'site: { type: string, default: "main" }',
        ]) {
            expect(y).toContain(kept);
        }

        const steps = ok(y);
        expect(steps[2].queue).toBe('ribs');
        expect(steps[2].retries).toBe('5');
        expect(steps[1].shell).toBe('deno');
        expect(steps[1].run).toBe('make\nmake test\n');
        expect(steps[0].with).toEqual([{ key: 'repo', value: 'x/y' }]);
        expect(steps[4].needs).toEqual(['snapshot', 'shops']);
        // the keys of a step stay where they were
        expect(y.indexOf('queue: ribs')).toBeLessThan(y.indexOf('retries: 5'));
    });

    it('writes a multi-line script as a block, and a value with `${{` back verbatim', () => {
        const y = updateStep(SRC, 'build', {
            run: 'echo "$HOME"\nif [ -n "$A" ]; then\n  echo ok\nfi',
            env: [{ key: 'SITE', value: '${{ params.site }}' }],
        });

        expect(y).toContain('run: |-');
        const build = ok(y)[1];
        expect(build.run).toBe(
            'echo "$HOME"\nif [ -n "$A" ]; then\n  echo ok\nfi',
        );
        expect(build.env).toEqual([{ key: 'SITE', value: '${{ params.site }}' }]);
    });

    it('takes a key out when it is cleared, and puts new keys in the usual order', () => {
        let y = updateStep(SRC, 'shops', {
            timeout: '',
            continueOnError: false,
            when: 'success',
        });
        let s = ok(y)[2];
        expect([s.timeout, s.continueOnError, s.when]).toEqual(['', false, '']);
        expect(y).not.toMatch(/timeout: 120/);

        y = updateStep(y, 'shops', { runsOn: ['pos', 'ribs02'], approval: true });
        s = ok(y)[2];
        expect(s.runsOn).toEqual(['pos', 'ribs02']);
        expect(s.approval).toBe(true);
        expect(y.indexOf('runs_on', y.indexOf('shops:'))).toBeGreaterThan(y.indexOf('queue: posv3'));
        expect(y.indexOf('approval: true')).toBeGreaterThan(y.indexOf('retries: 3'));
    });

    it('writes a matrix: a literal list, or a single expression', () => {
        const y = updateStep(SRC, 'shops', {
            matrix: [
                { key: 'region', value: 'a, b, c' },
                { key: 'shop', value: '${{ steps.checkout.outputs.shops }}' },
            ],
        });
        const m = ok(y)[2].matrix;
        expect(m).toEqual([
            { key: 'region', value: 'a, b, c' },
            { key: 'shop', value: '${{ steps.checkout.outputs.shops }}' },
        ]);
        expect(y).toContain('region: [ a, b, c ]');
    });
});

describe('every step kind: add, write, read back', () => {
    const kinds = [
        { type: 'job' as const },
        ...SHELLS.map((shell) => ({ type: 'script' as const, shell })),
        ...COMMON_STEPS.map((name) => ({ type: 'uses' as const, name })),
    ];

    it.each(kinds)('adds %o to a pipeline with comments', (spec) => {
        const { yaml, id } = addStep(SRC, spec, ['deploy']);
        const steps = ok(yaml);
        const added = steps.find((s) => s.id === id);

        expect(added).toBeDefined();
        expect(added?.needs).toEqual(['deploy']);
        expect(added?.kind).toBe(
            spec.type === 'uses' ? 'uses' : spec.type === 'script' ? 'script' : 'job',
        );

        if (spec.type === 'uses') {
            expect(added?.uses).toBe(spec.name);
            expect(added?.with.length).toBeGreaterThan(0);
        }

        if (spec.type === 'script') {
            expect(added?.shell || 'bash').toBe(spec.shell);
            expect(added?.run.length).toBeGreaterThan(0);
        }

        // nothing else moved
        expect(yaml.startsWith('# the nightly site build\nname: site # keep this name')).toBe(true);
        expect(yaml).toContain('# fetch the code first');
        expect(steps.slice(0, 5).map((s) => s.id)).toEqual(ok(SRC).map((s) => s.id));
    });

    it('builds a pipeline from nothing with every kind, and reads the same steps back', () => {
        let y = 'name: all\n';
        const ids: string[] = [];

        for (const spec of kinds) {
            const r = addStep(y, spec, ids.slice(-1));
            y = r.yaml;
            ids.push(r.id);
        }

        const steps = ok(y);
        expect(steps.map((s) => s.id)).toEqual(ids);
        expect(new Set(ids).size).toBe(kinds.length);
        // a chain: each needs the one before
        steps.slice(1).forEach((s, i) => expect(s.needs).toEqual([steps[i].id]));
        // secrets and network defaults of the common steps
        expect(steps.find((s) => s.id === 'checkout')?.env).toEqual([
            { key: 'GITHUB_TOKEN', value: '${{ secrets.github }}' },
        ]);
        expect(steps.find((s) => s.id === 'http')?.network).toBe(true);
        // reading, then writing nothing, is the same text
        expect(y.startsWith('name: all\nsteps:\n')).toBe(true);
        expect(parseSteps(y).ok).toBe(true);
    });

    it('gives a second step of the same kind its own id', () => {
        const a = addStep('name: x\n', { type: 'job' });
        const b = addStep(a.yaml, { type: 'job' });
        const c = addStep(b.yaml, { type: 'job' });
        expect([a.id, b.id, c.id]).toEqual(['job', 'job-2', 'job-3']);
    });
});

describe('edges are needs', () => {
    it('drawing an edge adds to needs, once, and keeps a flow list', () => {
        let y = addEdge(SRC, 'build', 'deploy');
        expect(ok(y)[4].needs).toEqual(['snapshot', 'build']);
        y = addEdge(y, 'build', 'deploy');
        expect(ok(y)[4].needs).toEqual(['snapshot', 'build']);

        // a step with no needs gets the key in front
        y = addEdge(y, 'checkout', 'shops');
        expect(ok(y)[2].needs).toEqual(['checkout']);
        expect(y.indexOf('needs: [ checkout ]')).toBeLessThan(y.indexOf('job: posv3.shops.list'));
    });

    it('deleting an edge removes from needs, and the key when none are left', () => {
        let y = removeEdge(SRC, 'shops', 'snapshot');
        expect(ok(y)[3].needs).toEqual(['build']);
        y = removeEdge(y, 'build', 'snapshot');
        expect(ok(y)[3].needs).toEqual([]);
        expect(y).not.toMatch(/snapshot:\n    needs/);
    });

    it('deleting a node takes it out of every needs', () => {
        const y = removeStep(SRC, 'snapshot');
        const steps = ok(y);
        expect(steps.map((s) => s.id)).toEqual(['checkout', 'build', 'shops', 'deploy']);
        expect(steps[3].needs).toEqual([]);
        expect(y).toContain('# fetch the code first');
        expect(y).toContain('unique: "build-1" # unknown to the canvas, kept');
    });

    it('renaming a step follows needs and steps.<id> in expressions', () => {
        const y = renameStep(SRC, 'shops', 'list-shops');
        const steps = ok(y);
        expect(steps[2].id).toBe('list-shops');
        expect(steps[3].needs).toEqual(['list-shops', 'build']);
        expect(steps[3].matrix[0].value).toBe('${{ steps.list-shops.outputs.shops }}');
        expect(() => renameStep(SRC, 'shops', 'build')).toThrow(/already/);
        expect(() => renameStep(SRC, 'shops', 'Bad Id')).toThrow(CanvasYamlError);
    });

    it('sees a loop before it is drawn', () => {
        const steps = ok(SRC);
        expect(wouldCycle(steps, 'deploy', 'checkout')).toBe(true);
        expect(wouldCycle(steps, 'checkout', 'deploy')).toBe(false);
        expect(wouldCycle(steps, 'build', 'build')).toBe(true);
    });
});

describe('arrange', () => {
    it('puts a step to the right of what it needs', () => {
        const at = arrange(ok(SRC));
        expect(at.build.x).toBeGreaterThan(at.checkout.x);
        expect(at.snapshot.x).toBeGreaterThan(at.build.x);
        expect(at.deploy.x).toBeGreaterThan(at.snapshot.x);
        expect(Object.keys(at)).toHaveLength(5);
    });
});

describe('validation errors land on the right node', () => {
    const lines = stepLines(SRC);

    it('knows the lines of each step', () => {
        expect(lines.checkout.from).toBe(8);
        expect(lines.build.from).toBeGreaterThan(lines.checkout.to - 1);
        expect(lines.deploy.to).toBeGreaterThanOrEqual(lines.deploy.from + 2);
    });

    it('maps by the step the message names', () => {
        const m = mapErrors(SRC, [
            'line 3: step `deploy` needs unknown step `bild`',
            'line 9: step `snapshot`: matrix `shop` must be a literal list',
        ]);
        expect(Object.keys(m.byStep).sort()).toEqual(['deploy', 'snapshot']);
        expect(m.general).toEqual([]);
    });

    it('maps by line number when the message names no step', () => {
        const m = mapErrors(SRC, [`line ${lines.shops.from + 1}: something odd`]);
        expect(m.byStep.shops).toEqual([`line ${lines.shops.from + 1}: something odd`]);
    });

    it('puts a cycle on every step in it, and the rest in general', () => {
        const m = mapErrors(SRC, [
            'line 20: steps form a cycle: build -> snapshot -> build',
            'line 2: pipeline name `X` must match ^[a-z0-9]',
            'line 1: unknown field `run`',
        ]);
        expect(Object.keys(m.byStep).sort()).toEqual(['build', 'snapshot']);
        expect(m.general).toHaveLength(2);
        expect(withoutLine(m.general[0])).toMatch(/^pipeline name/);
    });
});
