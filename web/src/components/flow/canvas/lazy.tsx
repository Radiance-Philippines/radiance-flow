/*
 * The canvas libraries (React Flow, dagre) are only needed on a pipeline's Canvas tab and on a run, so they load
 * when one opens, not with the first page: the rest of the app's bundle stays as small as before.
 */
import { lazy, Suspense } from 'react';
import type { CanvasEditorProps } from '@/components/flow/canvas/canvas-editor';
import { Loading } from '@/components/flow/flow-ui';
import type { StepRun } from '@/components/flow/types';
import { Skeleton } from '@/components/ui/skeleton';

const Editor = lazy(() =>
    import('@/components/flow/canvas/canvas-editor').then((m) => ({
        default: m.CanvasEditor,
    })),
);
const Run = lazy(() =>
    import('@/components/flow/canvas/run-canvas').then((m) => ({
        default: m.RunCanvas,
    })),
);

const History = lazy(() =>
    import('@/components/flow/canvas/run-canvas').then((m) => ({
        default: m.RunHistory,
    })),
);

const Placeholder = () => (
    <Loading>
        <Skeleton className="h-[24rem] w-full rounded-xl" />
    </Loading>
);

export function CanvasEditor(props: CanvasEditorProps) {
    return (
        <Suspense fallback={<Placeholder />}>
            <Editor {...props} />
        </Suspense>
    );
}

export function RunCanvas(props: {
    steps: StepRun[];
    picked: string | null;
    onPick: (key: string) => void;
}) {
    return (
        <Suspense fallback={<Placeholder />}>
            <Run {...props} />
        </Suspense>
    );
}

export function RunHistory(props: {
    steps: StepRun[];
    picked: string | null;
    onPick: (key: string) => void;
}) {
    return (
        <Suspense fallback={<Skeleton className="h-24 w-full rounded-xl" />}>
            <History {...props} />
        </Suspense>
    );
}
