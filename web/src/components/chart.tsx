/**
 * A small line chart for the Servers history (no chart library): times on x, one line per series, a gap where
 * the machine sent nothing (asleep, unreachable), the latest value in the legend, values under the pointer.
 */
import { useState } from 'react';

export type Series = { name: string; color: string; values: (number | null)[] };

export const SERIES_COLORS = [
    '#f38a35',
    '#4fc3f7',
    '#b388ff',
    '#66bb6a',
    '#ef5350',
    '#ffd54a',
];

const W = 600;
const PAD = { left: 44, right: 8, top: 8, bottom: 20 };

function tick(ts: number, long: boolean): string {
    return new Date(ts * 1000).toLocaleString(
        'en-US',
        long
            ? { weekday: 'short', day: 'numeric', timeZone: 'Asia/Manila' }
            : { hour: 'numeric', timeZone: 'Asia/Manila' },
    );
}

export function LineChart({
    title,
    t,
    span,
    series,
    max,
    format,
    height = 150,
}: {
    title: string;
    t: number[];
    span: number;
    series: Series[];
    max?: number;
    format: (v: number) => string;
    height?: number;
}) {
    const [hover, setHover] = useState<number | null>(null);
    if (t.length === 0) return null;
    const values = series.flatMap((s) =>
        s.values.filter((v): v is number => v !== null),
    );
    const top = max ?? Math.max(1, ...values) * 1.15;
    const t0 = t[0];
    const t1 = t[t.length - 1];
    const long = t1 - t0 > 2 * 86400;
    const x = (ts: number) =>
        PAD.left +
        (t1 > t0 ? (ts - t0) / (t1 - t0) : 0.5) * (W - PAD.left - PAD.right);
    const y = (v: number) =>
        PAD.top +
        (1 - Math.min(v, top) / top) * (height - PAD.top - PAD.bottom);
    const path = (vals: (number | null)[]) => {
        let d = '';
        let pen = false;
        vals.forEach((v, i) => {
            const gap = i > 0 && t[i] - t[i - 1] > 3 * span;
            if (v === null || gap) pen = false;
            if (v === null) return;
            d += `${pen ? 'L' : 'M'}${x(t[i]).toFixed(1)},${y(v).toFixed(1)} `;
            pen = true;
        });
        return d;
    };
    const ticks = [0, 0.5, 1].map((f) => t0 + f * (t1 - t0));
    const move = (e: React.MouseEvent<SVGSVGElement>) => {
        const box = e.currentTarget.getBoundingClientRect();
        const px = ((e.clientX - box.left) / box.width) * W;
        let best = 0;
        t.forEach((ts, i) => {
            if (Math.abs(x(ts) - px) < Math.abs(x(t[best]) - px)) best = i;
        });
        setHover(best);
    };
    const at = hover ?? t.length - 1;

    return (
        <figure className="min-w-0">
            <figcaption className="mb-1 flex flex-wrap items-baseline justify-between gap-x-3 text-xs">
                <span className="font-semibold text-foreground">{title}</span>
                <span className="text-muted-foreground">
                    {hover !== null
                        ? new Date(t[at] * 1000).toLocaleString('en-US', {
                              weekday: 'short',
                              hour: 'numeric',
                              minute: '2-digit',
                              timeZone: 'Asia/Manila',
                          })
                        : 'now'}
                </span>
            </figcaption>
            <svg
                viewBox={`0 0 ${W} ${height}`}
                className="h-auto w-full touch-none"
                onMouseMove={move}
                onMouseLeave={() => setHover(null)}
                role="img"
                aria-label={title}
            >
                {[0, 0.5, 1].map((f) => (
                    <g key={f}>
                        <line
                            x1={PAD.left}
                            x2={W - PAD.right}
                            y1={y(top * f)}
                            y2={y(top * f)}
                            className="stroke-border"
                            strokeDasharray={f ? '3 3' : undefined}
                        />
                        <text
                            x={PAD.left - 6}
                            y={y(top * f) + 3}
                            textAnchor="end"
                            className="fill-muted-foreground text-[10px]"
                        >
                            {format(top * f)}
                        </text>
                    </g>
                ))}
                {ticks.map((ts, i) => (
                    <text
                        key={i}
                        x={x(ts)}
                        y={height - 4}
                        textAnchor={
                            i === 0 ? 'start' : i === 2 ? 'end' : 'middle'
                        }
                        className="fill-muted-foreground text-[10px]"
                    >
                        {tick(ts, long)}
                    </text>
                ))}
                {series.map((s) => (
                    <path
                        key={s.name}
                        d={path(s.values)}
                        fill="none"
                        stroke={s.color}
                        strokeWidth={1.6}
                        strokeLinejoin="round"
                    />
                ))}
                {hover !== null && (
                    <line
                        x1={x(t[at])}
                        x2={x(t[at])}
                        y1={PAD.top}
                        y2={height - PAD.bottom}
                        className="stroke-muted-foreground"
                        strokeWidth={0.8}
                    />
                )}
            </svg>
            <div className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5 text-xs">
                {series.map((s) => (
                    <span key={s.name} className="whitespace-nowrap">
                        <span
                            className="mr-1 inline-block size-2 rounded-full align-middle"
                            style={{ background: s.color }}
                        />
                        {s.name}{' '}
                        <b className="tabular-nums">
                            {s.values[at] === null || s.values[at] === undefined
                                ? '–'
                                : format(s.values[at] as number)}
                        </b>
                    </span>
                ))}
            </div>
        </figure>
    );
}
