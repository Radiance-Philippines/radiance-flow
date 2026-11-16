import type { ReactFlowInstance } from '@xyflow/react';

/** Below this zoom the node text is too small to read: pan instead of shrinking further */
export const READABLE_ZOOM = 0.75;

/**
 * Fit the graph in the view, but never below `minZoom`. When the graph would need a smaller zoom than that, it is
 * shown at `minZoom` with its top left at the corner, so the first step is in view and the rest is a pan away
 * (fitView would centre it, and cut the first steps off on a phone).
 */
export function fitReadable(
    // eslint-disable-next-line @typescript-eslint/no-explicit-any -- any node type
    rf: Pick<ReactFlowInstance<any, any>, 'getNodes' | 'getNodesBounds' | 'setViewport'>,
    size: { width: number; height: number },
    { minZoom = READABLE_ZOOM, padding = 24, duration = 0 } = {},
): void {
    const nodes = rf.getNodes();

    if (nodes.length === 0 || size.width <= 0 || size.height <= 0) {
        return;
    }

    const b = rf.getNodesBounds(nodes);
    const fits = Math.min(
        (size.width - padding * 2) / Math.max(b.width, 1),
        (size.height - padding * 2) / Math.max(b.height, 1),
    );
    const zoom = Math.min(1, Math.max(minZoom, fits));
    const centred = fits >= minZoom;
    const x = centred
        ? (size.width - b.width * zoom) / 2 - b.x * zoom
        : padding - b.x * zoom;
    const y =
        size.height - b.height * zoom >= padding * 2
            ? (size.height - b.height * zoom) / 2 - b.y * zoom
            : padding - b.y * zoom;

    void rf.setViewport({ x, y, zoom }, { duration });
}
