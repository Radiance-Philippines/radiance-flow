import { afterEach, describe, expect, it, vi } from 'vitest';
import { bytes, filled, FieldFailure, handlers, jobDetail, toList, toMap } from '@/lib/actions';
import flow, { parseAction } from '@/lib/routes';

const answers = (...bodies: unknown[]) => {
    const spy = vi.spyOn(globalThis, 'fetch');

    for (const b of bodies) {
        spy.mockImplementationOnce(() => Promise.resolve(new Response(JSON.stringify(b), { status: 200 })));
    }

    return spy;
};

const sentBody = (spy: ReturnType<typeof vi.spyOn>, n = 0) =>
    JSON.parse(String((spy.mock.calls[n] as [string, RequestInit])[1].body));

afterEach(() => vi.restoreAllMocks());

describe('routes', () => {
    it('builds pages and change addresses the pages already use', () => {
        expect(flow.jobs.index.url({ query: { state: 'failed', q: '' } })).toBe('/jobs?state=failed');
        expect(flow.pipelines.runs.show.url({ id: 'a b' })).toBe('/runs/a%20b');
        expect(flow.overview()).toBe('/');
        expect(parseAction(flow.jobs.retry.url({ id: '01H' }))).toMatchObject({ name: 'jobs.retry', key: '01H' });
        expect(parseAction(flow.runners.lookup.url({ query: { name: 'x' } }))?.query.get('name')).toBe('x');
    });
});

describe('request building', () => {
    it('drops empty fields and turns lists and maps into what Flow takes', () => {
        expect(filled({ a: '', b: [], c: {}, d: null, e: 0, f: false })).toEqual({ e: 0, f: false });
        expect(toList('a, b\nc  ')).toEqual(['a', 'b', 'c']);
        expect(toList('  ')).toBeUndefined();
        expect(toMap({ n: 1, ok: true })).toEqual({ n: '1', ok: 'true' });
        expect(toMap({})).toBeUndefined();
    });

    it('saves a repo pipeline with commit: true and a message, and refuses without one', async () => {
        await expect(handlers['pipelines.save']('', { yaml: 'name: x', source: 'repo', message: ' ' })).rejects.toBeInstanceOf(
            FieldFailure,
        );

        const spy = answers({ name: 'deploy' });
        const r = await handlers['pipelines.save']('', {
            yaml: 'name: deploy',
            source: 'repo',
            repo: 'o/r',
            path: 'p.yml',
            sha: 's',
            ref: 'main',
            message: 'tweak',
        });

        expect(sentBody(spy)).toMatchObject({ source: 'PIPELINE_SOURCE_REPO', commit: true, message: 'tweak', repo: 'o/r' });
        expect(r.to).toBe('/pipelines/deploy');
    });

    it('a Flow-kept pipeline sends no commit', async () => {
        const spy = answers({ name: 'x' });

        await handlers['pipelines.save']('', { yaml: 'name: x', source: 'flow' });
        expect(sentBody(spy)).toEqual({ yaml: 'name: x', source: 'PIPELINE_SOURCE_FLOW' });
    });

    it('shows a new webhook secret once, straight from the answer', async () => {
        const spy = answers({ secret: 's3cret', url: 'https://flow/hook/1' });
        const r = await handlers['webhooks.save']('', { name: 'gh', target: 'repo', repo: 'o/r', auth: 'github' });

        expect(sentBody(spy)).toMatchObject({ name: 'gh', auth: 'HOOK_AUTH_GITHUB', repo: 'o/r', enabled: true });
        expect(r.secret?.fields).toEqual([
            { label: 'Secret', value: 's3cret' },
            { label: 'URL', value: 'https://flow/hook/1' },
        ]);
    });

    it('makes a registration code', async () => {
        answers({ code: 'ABC', command: 'flow-runner register', name: 'ribs9', expiresAt: '1' });
        const r = await handlers['runners.registrations.store']('', { kind: 'RUNNER_KIND_MACHINE', name: 'ribs9', capacity: '4' });

        expect(r.secret?.fields[0]).toEqual({ label: 'One-time code (valid 1 hour)', value: 'ABC' });
    });

    it('builds a schedule for a pipeline target', async () => {
        const spy = answers({});

        await handlers['schedules.save']('', {
            name: 'nightly',
            cron: '0 3 * * *',
            timezone: 'Asia/Manila',
            target: 'pipeline',
            pipeline: 'deploy',
            overlap: 'skip',
            catchUp: 'once',
            enabled: true,
        });
        expect(sentBody(spy)).toMatchObject({ pipeline: 'deploy', overlap: 'OVERLAP_SKIP', catchUp: 'CATCH_UP_ONCE', enabled: true });
    });
});

describe('job detail', () => {
    it('decodes the payload and each attempt tail', () => {
        const b64 = (s: string) => btoa(s);
        const d = jobDetail({
            job: { spec: { payload: b64('{"a":1}') }, checkpoint: 'x' },
            attempts: [{ outputTail: b64('hello é') }, {}],
        });

        expect(d.payloadText).toBe('{"a":1}');
        expect(d.payloadJson).toBe(true);
        expect(d.job.spec.payload).toBeUndefined();
        expect(d.job.checkpoint).toBeUndefined();
        expect(d.attempts[1].outputText).toBeNull();
        expect(bytes('')).toBeNull();
    });

    it('a long log keeps its Set up job section and the last 64 KB', () => {
        const setup = '::group::Set up job\nRunner: a\n::endgroup::\n';
        const d = jobDetail({ attempts: [{ outputTail: btoa(setup + 'x'.repeat(70000) + 'END') }] });
        const text = d.attempts[0].outputText as string;

        expect(text.startsWith(setup)).toBe(true);
        expect(text.endsWith('END')).toBe(true);
        expect(text.length).toBe(setup.length + 65536);
    });
});
