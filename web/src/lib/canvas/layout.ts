/** Auto layout with dagre: left to right, a step to the right of every step it needs */
import dagre from '@dagrejs/dagre';

export const NODE_W = 208;
export const NODE_H = 84;

export type XY = { x: number; y: number };

export function arrange(
    steps: { id: string; needs: string[] }[],
): Record<string, XY> {
    const g = new dagre.graphlib.Graph();
    g.setGraph({ rankdir: 'LR', nodesep: 28, ranksep: 70, marginx: 20, marginy: 20 });
    g.setDefaultEdgeLabel(() => ({}));

    const ids = new Set(steps.map((s) => s.id));

    for (const s of steps) {
        g.setNode(s.id, { width: NODE_W, height: NODE_H });
    }

    for (const s of steps) {
        for (const n of s.needs) {
            if (ids.has(n) && n !== s.id) {
                g.setEdge(n, s.id);
            }
        }
    }

    dagre.layout(g);

    const out: Record<string, XY> = {};

    for (const s of steps) {
        const n = g.node(s.id);
        // dagre gives the centre; React Flow wants the top left
        out[s.id] = { x: n.x - NODE_W / 2, y: n.y - NODE_H / 2 };
    }

    return out;
}
