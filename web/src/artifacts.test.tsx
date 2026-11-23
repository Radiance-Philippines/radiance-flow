import { render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ArtifactsTab, artifactUrl } from '@/components/flow/artifacts';

const now = Date.now();
const item = (extra: Record<string, unknown> = {}) => ({
    name: 'evidence',
    step: 'evidence_upload',
    size: 2_500_000,
    sha256: 'a'.repeat(64),
    createdAt: now - 60_000,
    expiresAt: now + 30 * 86_400_000,
    expired: false,
    keepDays: 30,
    ...extra,
});

function answer(status: number, body: unknown) {
    return vi.spyOn(globalThis, 'fetch').mockImplementation(() => Promise.resolve(new Response(JSON.stringify(body), { status })));
}

afterEach(() => vi.restoreAllMocks());

describe('the run page Artifacts tab', () => {
    it('lists name, size, step and time with Open and Download', async () => {
        const f = answer(200, { artifacts: [item()] });
        render(<ArtifactsTab run="01RUN" />);
        expect(await screen.findByText('evidence.html')).toBeInTheDocument();
        expect(screen.getByText('2.4 MB')).toBeInTheDocument();
        expect(screen.getByText('evidence_upload')).toBeInTheDocument();
        const open = screen.getByRole('link', { name: /Open/ });
        expect(open).toHaveAttribute('href', '/_flow/artifact/01RUN/evidence');
        expect(open).toHaveAttribute('target', '_blank');
        expect(open).toHaveAttribute('rel', expect.stringContaining('noopener'));
        expect(screen.getByRole('link', { name: /Download/ })).toHaveAttribute('href', '/_flow/artifact/01RUN/evidence?download=1');
        expect(String(f.mock.calls[0]?.[0])).toBe('/_flow/artifacts/01RUN');
    });

    it('an expired file says so and has no buttons', async () => {
        answer(200, { artifacts: [item({ expired: true })] });
        render(<ArtifactsTab run="01RUN" />);
        expect(await screen.findByText('expired after 30 days')).toBeInTheDocument();
        expect(screen.queryByRole('link', { name: /Open/ })).toBeNull();
        expect(screen.queryByRole('link', { name: /Download/ })).toBeNull();
    });

    it('covers empty, signed-out and not-allowed states', async () => {
        answer(200, { artifacts: [] });
        const a = render(<ArtifactsTab run="01RUN" />);
        expect(await screen.findByText('No artifacts')).toBeInTheDocument();
        a.unmount();
        answer(401, {});
        const b = render(<ArtifactsTab run="01RUN" />);
        expect(await screen.findByText(/Sign in again/)).toBeInTheDocument();
        b.unmount();
        answer(403, {});
        render(<ArtifactsTab run="01RUN" />);
        expect(await screen.findByText(/may not view/)).toBeInTheDocument();
    });

    it('builds safe urls', () => {
        expect(artifactUrl('01RUN', 'a b/c')).toBe('/_flow/artifact/01RUN/a%20b%2Fc');
    });
});
