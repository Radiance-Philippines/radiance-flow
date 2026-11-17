import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { MemoryRouter } from 'react-router';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { AppRoutes } from '@/app';
import { resetConnection } from '@/lib/connection';
import { MeProvider } from '@/lib/page-data';
import { markSignedIn, resetSession, type Me } from '@/lib/session';

const json = (body: unknown, status = 200) => () => new Response(JSON.stringify(body), { status });

type Routes = Record<string, (body: Record<string, unknown>) => Response>;

function flow(routes: Routes) {
    return vi.spyOn(globalThis, 'fetch').mockImplementation((input, init) => {
        const url = String(input).replace(/^.*radiance\.flow\.v1\./, '');
        const make = routes[url];
        const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};

        return Promise.resolve(make ? make(body) : new Response(JSON.stringify({ code: 'unavailable', message: 'x' }), { status: 503 }));
    });
}

function open(path: string, me: Me) {
    markSignedIn();

    return render(
        <MemoryRouter initialEntries={[path]}>
            <MeProvider value={me}>
                <AppRoutes />
            </MeProvider>
        </MemoryRouter>,
    );
}

const owner: Me = { name: 'Dran', role: 'owner' };
const staff: Me = { name: 'Sam', role: 'staff' };
const now = Date.now();

const point = (i: number, extra: Record<string, unknown> = {}) => ({
    sha: `${i}`.repeat(40).slice(0, 40),
    at: String(now - (10 - i) * 3_600_000),
    hasTests: true,
    testsPassed: String(100 + i),
    testsFailed: i === 9 ? '2' : undefined,
    hasCoverage: true,
    linesPct: 70 + i,
    branchesPct: 55 + i,
    hasLint: true,
    lintWarnings: String(20 - i),
    hasSecurity: true,
    high: i === 9 ? '1' : undefined,
    low: '3',
    verdict: i === 9 ? 'failed' : 'passed',
    ...extra,
});

const latest = point(9, { verdictReason: '2 failing tests; 1 finding at high or above', diffPct: -1, dropped: '12' });

const repoAnswer = (extra: Record<string, unknown> = {}) => ({
    settings: { fullName: 'Acme/app', failSeverity: 'high', minCoverage: -1 },
    latest,
    trend: [1, 2, 3, 4, 5, 6, 7, 8, 9].map((i) => point(i)),
    defaultBranch: 'main',
    ...extra,
});

const finding = (i: number, severity: string, extra: Record<string, unknown> = {}) => ({
    finding: { kind: 'security', tool: 'gitleaks', rule: `rule-${i}`, severity, path: `src/f${i}.rs`, line: String(i + 1), message: `message ${i}`, fingerprint: `fp${i}` },
    state: 'open',
    sha: 'a'.repeat(40),
    ...extra,
});

const findingsAnswer = (rows: unknown[], total = rows.length) => ({ findings: rows, page: { next: '', total: String(total) }, tools: ['gitleaks', 'osv-scanner'] });

const files = [
    { path: 'src/a.rs', linesTotal: '50', linesHit: '10', branchesTotal: '4', branchesHit: '1' },
    { path: 'src/b.rs', linesTotal: '40', linesHit: '40' },
];

const detail = {
    repo: { fullName: 'Acme/app', defaultBranch: 'main', pipelines: 1, flowFiles: 1, lastEvent: 'push', lastEventAt: String(now - 60_000) },
    pipelines: [],
    runs: [],
    pulls: [{ number: '7', title: 'Add kits', author: 'dev', url: 'https://github.com/x/pull/7', checkState: 'passed', headSha: 'b'.repeat(40), runs: [] }],
    htmlUrl: 'https://github.com/Acme/app',
};

const base = (extra: Routes = {}): Routes => ({
    'Github/GetRepo': json(detail),
    'Quality/GetRepo': json(repoAnswer()),
    'Quality/ListFindings': json(findingsAnswer([finding(1, 'high'), finding(2, 'low')])),
    'Quality/ListCoverage': json({ files, page: { next: '', total: '2' }, sha: 'a'.repeat(40) }),
    ...extra,
});

describe('the Code quality tab of a repository', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    it('shows the default branch status, the numbers, the trends, findings and coverage per file', async () => {
        flow(base());
        open('/repositories/Acme/app?tab=quality', owner);

        expect(await screen.findByText('Quality gate failed')).toBeInTheDocument();
        expect(screen.getByText('2 failing tests; 1 finding at high or above.')).toBeInTheDocument();
        expect(screen.getByText(/12 more findings did not fit/)).toBeInTheDocument();
        const tests = document.querySelector('[data-test="tile-tests"]');
        expect(tests).toHaveTextContent('109 passed');
        expect(tests).toHaveTextContent('2 failed');
        expect(document.querySelector('[data-test="tile-coverage"]')).toHaveTextContent('79.0%');
        expect(document.querySelector('[data-test="tile-security-findings"]')).toHaveTextContent('1 high');
        expect(screen.getByRole('img', { name: 'Coverage' })).toBeInTheDocument();
        expect(screen.getByRole('img', { name: 'Security findings' })).toBeInTheDocument();
        // findings table
        expect(await screen.findByText('message 1')).toBeInTheDocument();
        expect(screen.getByText('src/f1.rs:2')).toBeInTheDocument();
        // coverage per file
        expect(await screen.findByText('src/a.rs')).toBeInTheDocument();
        expect(screen.getByText('20.0%')).toBeInTheDocument();
        expect(screen.getByText('10 / 50')).toBeInTheDocument();
    });

    it('asks Flow for the findings with the filters from the address', async () => {
        const calls = flow(base());
        open('/repositories/Acme/app?tab=quality&f_tool=osv-scanner&f_severity=high&f_state=fixed', owner);

        await screen.findByText('message 1');
        const asked = calls.mock.calls.filter((c) => String(c[0]).endsWith('Quality/ListFindings')).map((c) => JSON.parse(String(c[1]?.body)) as Record<string, unknown>);

        expect(asked.some((b) => b.tool === 'osv-scanner' && b.severity === 'high' && b.state === 'fixed' && b.fullName === 'Acme/app')).toBe(true);
    });

    it('says so when nothing has been reported, with the steps to add', async () => {
        flow(base({ 'Quality/GetRepo': json({ settings: { failSeverity: 'high', minCoverage: -1 }, defaultBranch: 'main' }), 'Quality/ListFindings': json(findingsAnswer([])), 'Quality/ListCoverage': json({}) }));
        open('/repositories/Acme/app?tab=quality', owner);

        expect(await screen.findByText('No quality results on the default branch yet')).toBeInTheDocument();
        expect(await screen.findByText('No open findings')).toBeInTheDocument();
        expect(await screen.findByText('No coverage yet')).toBeInTheDocument();
        expect(document.querySelector('[data-test="quality-trends"]')).toBeNull();
    });

    it('shows Flow being unreachable and a refusal of the findings', async () => {
        flow(base({ 'Quality/GetRepo': json({ code: 'unavailable', message: 'down' }, 503), 'Quality/ListFindings': json({ code: 'internal', message: 'the database is busy' }, 500) }));
        open('/repositories/Acme/app?tab=quality', owner);

        expect(await screen.findByText('Flow is unreachable')).toBeInTheDocument();
        expect(await screen.findByText('Could not read the findings')).toBeInTheDocument();
    });

    it('lets the owner save the gate and keeps staff from changing it', async () => {
        const put = vi.fn(() => new Response(JSON.stringify({ fullName: 'Acme/app', failSeverity: 'medium', minCoverage: 80 }), { status: 200 }));
        const calls = flow(base({ 'Quality/PutSettings': put }));
        open('/repositories/Acme/app?tab=quality', owner);

        const min = await screen.findByLabelText(/Fail below this line coverage/);
        await userEvent.type(min, '80');
        await userEvent.click(screen.getByRole('button', { name: /save quality settings/i }));

        await waitFor(() => expect(calls.mock.calls.some((c) => String(c[0]).endsWith('Quality/PutSettings'))).toBe(true));
        const body = JSON.parse(String(calls.mock.calls.find((c) => String(c[0]).endsWith('Quality/PutSettings'))?.[1]?.body)) as Record<string, unknown>;

        expect(body).toMatchObject({ fullName: 'Acme/app', failSeverity: 'high', minCoverage: 80 });

        document.body.innerHTML = '';
        flow(base());
        open('/repositories/Acme/app?tab=quality', staff);
        expect(await screen.findByLabelText(/Fail below this line coverage/)).toBeDisabled();
        expect(screen.getByRole('button', { name: /save quality settings/i })).toBeDisabled();
    });

    it('refuses a coverage threshold that is not a percentage before calling Flow', async () => {
        const calls = flow(base({ 'Quality/PutSettings': json({}) }));
        open('/repositories/Acme/app?tab=quality', owner);

        await userEvent.type(await screen.findByLabelText(/Fail below this line coverage/), '150');
        await userEvent.click(screen.getByRole('button', { name: /save quality settings/i }));

        expect(await screen.findByText(/A number from 0 to 100/)).toBeInTheDocument();
        expect(calls.mock.calls.some((c) => String(c[0]).endsWith('Quality/PutSettings'))).toBe(false);
    });

    it('does not ask for any quality data on the overview', async () => {
        const calls = flow(base());
        open('/repositories/Acme/app', owner);

        expect(await screen.findByText('Open pull requests')).toBeInTheDocument();
        expect(calls.mock.calls.some((c) => String(c[0]).includes('Quality/'))).toBe(false);
    });
});

describe('the quality panel of a pull request', () => {
    beforeEach(() => {
        resetSession();
        resetConnection();
    });
    afterEach(() => vi.restoreAllMocks());

    const pull = {
        settings: { failSeverity: 'high', minCoverage: -1 },
        latest: { ...point(9), pr: '7', diffPct: 62.5, verdict: 'failed', verdictReason: '1 finding at high or above' },
        newFindings: [{ kind: 'security', tool: 'gitleaks', rule: 'aws', severity: 'high', path: 'src/new.rs', line: '4', message: 'a key <b>bold</b>', fingerprint: 'n1' }],
        newTotal: '1',
    };

    it('opens under the pull request with diff coverage and the new findings, as text', async () => {
        const calls = flow(base({ 'Quality/GetPull': json(pull) }));
        open('/repositories/Acme/app', owner);

        const li = (await screen.findByText(/#7 Add kits/)).closest('li') as HTMLElement;
        await userEvent.click(within(li).getByRole('button', { name: /code quality/i }));

        expect(await within(li).findByText('Diff coverage 62.5%')).toBeInTheDocument();
        expect(within(li).getByText('New findings (1)')).toBeInTheDocument();
        expect(within(li).getByText('src/new.rs:4')).toBeInTheDocument();
        // a report's text is never HTML
        expect(within(li).getByText('a key <b>bold</b>')).toBeInTheDocument();
        expect(li.querySelector('b')).toBeNull();
        const asked = JSON.parse(String(calls.mock.calls.find((c) => String(c[0]).endsWith('Quality/GetPull'))?.[1]?.body)) as Record<string, unknown>;

        expect(asked).toMatchObject({ fullName: 'Acme/app', number: '7' });
    });

    it('says when the pull request has no results, and offers Try again when Flow fails', async () => {
        flow(base({ 'Quality/GetPull': json({ settings: {} }) }));
        open('/repositories/Acme/app', owner);
        let li = (await screen.findByText(/#7 Add kits/)).closest('li') as HTMLElement;
        await userEvent.click(within(li).getByRole('button', { name: /code quality/i }));

        expect(await within(li).findByText(/No quality results for this pull request yet/)).toBeInTheDocument();

        document.body.innerHTML = '';
        let fail = true;
        flow(base({ 'Quality/GetPull': () => (fail ? new Response(JSON.stringify({ code: 'internal', message: 'busy' }), { status: 500 }) : new Response(JSON.stringify(pull))) }));
        open('/repositories/Acme/app', owner);
        li = (await screen.findByText(/#7 Add kits/)).closest('li') as HTMLElement;
        await userEvent.click(within(li).getByRole('button', { name: /code quality/i }));

        expect(await within(li).findByText('Could not read the quality of this pull request')).toBeInTheDocument();
        fail = false;
        await userEvent.click(within(li).getByRole('button', { name: /try again/i }));

        expect(await within(li).findByText('Diff coverage 62.5%')).toBeInTheDocument();
    });
});
