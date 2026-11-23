import { Download, ExternalLink, FileText, TriangleAlert } from 'lucide-react';
import { useEffect, useState } from 'react';
import { fAgo, fBytes, fWhen } from '@/components/flow/flow-ui';
import { Callout, EmptyState } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import { Skeleton } from '@/components/ui/skeleton';
import {
    Table,
    TableBody,
    TableCell,
    TableHead,
    TableHeader,
    TableRow,
} from '@/components/ui/table';

/** One `.html` file a step of the run kept on its runner (`upload-artifact`). */
export type RunArtifact = {
    name: string;
    step: string;
    size: number;
    sha256: string;
    createdAt: number;
    expiresAt: number;
    expired: boolean;
    keepDays: number;
};

type State =
    | { kind: 'loading' }
    | { kind: 'error'; message: string }
    | { kind: 'ready'; items: RunArtifact[] };

/** Opens in a new tab: Flow answers it with a sandboxed page (no cookies, no network for its scripts). */
export const artifactUrl = (run: string, name: string, download = false) =>
    `/_flow/artifact/${encodeURIComponent(run)}/${encodeURIComponent(name)}${download ? '?download=1' : ''}`;

export async function loadArtifacts(
    run: string,
    signal?: AbortSignal,
): Promise<RunArtifact[]> {
    const response = await fetch(`/_flow/artifacts/${encodeURIComponent(run)}`, {
        credentials: 'same-origin',
        headers: { Accept: 'application/json' },
        signal,
    });

    if (!response.ok) {
        throw new Error(
            response.status === 401
                ? 'Sign in again to see the artifacts.'
                : response.status === 403
                  ? 'You may not view this run’s artifacts.'
                  : 'Flow can’t list the artifacts right now.',
        );
    }

    const body = (await response.json()) as { artifacts?: RunArtifact[] };

    return body.artifacts ?? [];
}

/** How many artifacts a run has, for the tab's label (null until known). */
export function useArtifactCount(run: string): number | null {
    const [count, setCount] = useState<number | null>(null);

    useEffect(() => {
        const abort = new AbortController();

        loadArtifacts(run, abort.signal)
            .then((a) => setCount(a.length))
            .catch(() => undefined);

        return () => abort.abort();
    }, [run]);

    return count;
}

export function ArtifactsTab({ run }: { run: string }) {
    const [state, setState] = useState<State>({ kind: 'loading' });

    useEffect(() => {
        const abort = new AbortController();

        loadArtifacts(run, abort.signal)
            .then((items) => setState({ kind: 'ready', items }))
            .catch((e: unknown) => {
                if (e instanceof DOMException && e.name === 'AbortError') {
                    return;
                }

                setState({
                    kind: 'error',
                    message:
                        e instanceof Error && e.message !== ''
                            ? e.message
                            : 'Flow can’t be reached right now.',
                });
            });

        return () => abort.abort();
    }, [run]);

    if (state.kind === 'loading') {
        return (
            <div className="flex flex-col gap-2" data-test="artifacts-loading">
                <Skeleton className="h-9 w-full" />
                <Skeleton className="h-9 w-full" />
            </div>
        );
    }

    if (state.kind === 'error') {
        return (
            <Callout tone="error" icon={TriangleAlert} title="Artifacts">
                {state.message}
            </Callout>
        );
    }

    if (state.items.length === 0) {
        return (
            <EmptyState icon={FileText} title="No artifacts">
                A step with <code>uses: upload-artifact</code> keeps an .html
                file here for 30 days.
            </EmptyState>
        );
    }

    return (
        <div className="flex flex-col gap-2" data-test="artifacts">
            <Table>
                <TableHeader>
                    <TableRow>
                        <TableHead>Name</TableHead>
                        <TableHead>Size</TableHead>
                        <TableHead>Step</TableHead>
                        <TableHead>Uploaded</TableHead>
                        <TableHead className="text-right">File</TableHead>
                    </TableRow>
                </TableHeader>
                <TableBody>
                    {state.items.map((a) => (
                        <TableRow key={a.name} data-test={`artifact-${a.name}`}>
                            <TableCell className="font-mono text-xs">
                                {a.name}.html
                            </TableCell>
                            <TableCell>{fBytes(a.size)}</TableCell>
                            <TableCell className="font-mono text-xs">
                                {a.step}
                            </TableCell>
                            <TableCell title={fWhen(a.createdAt)}>
                                {fAgo(a.createdAt)}
                            </TableCell>
                            <TableCell className="text-right">
                                {a.expired ? (
                                    <span
                                        className="text-sm text-muted-foreground"
                                        data-test="artifact-expired"
                                    >
                                        expired after {a.keepDays || 30} days
                                    </span>
                                ) : (
                                    <span className="inline-flex gap-2">
                                        <Button size="sm" variant="outline" asChild>
                                            <a
                                                href={artifactUrl(run, a.name)}
                                                target="_blank"
                                                rel="noopener noreferrer"
                                            >
                                                <ExternalLink className="size-4" />{' '}
                                                Open
                                            </a>
                                        </Button>
                                        <Button size="sm" variant="outline" asChild>
                                            <a
                                                href={artifactUrl(run, a.name, true)}
                                                download={`${a.name}.html`}
                                            >
                                                <Download className="size-4" />{' '}
                                                Download
                                            </a>
                                        </Button>
                                    </span>
                                )}
                            </TableCell>
                        </TableRow>
                    ))}
                </TableBody>
            </Table>
            <p className="text-xs text-muted-foreground">
                At most 10 files per run. They open in a locked-down page and are
                deleted {state.items[0]?.keepDays || 30} days after the upload.
            </p>
        </div>
    );
}
