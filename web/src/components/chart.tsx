/**
 * A small line chart for the Servers history (no chart library): times on x, one line per series, a gap where
 * the machine sent nothing (asleep, unreachable), the latest value in the legend, values under the pointer.
 */
import { useEffect, useRef, useState } from 'react';

export type Series = { name: string; color: string; values: (number | null)[] };

export const SERIES_COLORS = [
    '#f38a35',
    '#4fc3f7',
    '#b388ff',
    '#66bb6a',
    '#ef5350',
    '#ffd54a',
];

const PAD = { left: 40, right: 12, top: 10, bottom: 24 };
/** the axis text is the page's own small text (12 px) at any width: the SVG is drawn at its real pixel width */
const FONT = 12;
/** room one x label needs, so ticks are thinned to never touch */
const LABEL_W = 84;

/** The width the chart has, kept up to date as the page resizes */
function useWidth(): [React.RefObject<HTMLElement | null>, number] {
    const ref = useRef<HTMLElement>(null);
    const [w, setW] = useState(600);

    useEffect(() => {
        const el = ref.current;

        if (!el) return;

        const read = () => setW(Math.max(160, Math.round(el.getBoundingClientRect().width)) || 600);

        read();

        const ro = new ResizeObserver(read);

        ro.observe(el);

        return () => ro.disconnect();
    }, []);

    return [ref, w];
}

/** 'day' for spans over two days, 'hour' up to a day, else hour and minute */
function tick(ts: number, mode: 'day' | 'hour' | 'minute'): string {
    return new Date(ts * 1000).toLocaleString(
        'en-US',
        mode === 'day'
            ? { weekday: 'short', day: 'numeric', timeZone: 'Asia/Manila' }
            : mode === 'hour'
              ? { hour: 'numeric', timeZone: 'Asia/Manila' }
              : { hour: 'numeric', minute: '2-digit', timeZone: 'Asia/Manila' },
    );
}

/** The smallest 1, 2, 2.5 or 5 × 10^k that is at least v: grid lines at 0, step, 2·step read as round numbers
 *  (a peak of 1 job gives 0 / 1 / 2, never "0 / 1 / 1"). */
export function niceStep(v: number): number {
    if (!(v > 0)) return 1;
    const p = 10 ** Math.floor(Math.log10(v));
    for (const m of [1, 2, 2.5, 5]) {
        if (m * p >= v) return m * p;
    }
    return 10 * p;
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
    const [box, W] = useWidth();
    if (t.length === 0) return null;
    const values = series.flatMap((s) =>
        s.values.filter((v): v is number => v !== null),
    );
    const top = max ?? 2 * niceStep((Math.max(1, ...values) * 1.05) / 2);
    const t0 = t[0];
    const t1 = t[t.length - 1];
    const mode = t1 - t0 > 2 * 86400 ? 'day' : t1 - t0 > 6 * 3600 ? 'hour' : 'minute';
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
    // as many evenly spaced ticks as fit, never two with the same text
    const room = Math.max(1, Math.floor((W - PAD.left - PAD.right) / LABEL_W));
    const count = Math.max(2, Math.min(room, 6));
    const ticks = Array.from({ length: count }, (_, i) => t0 + (i / (count - 1)) * (t1 - t0)).filter(
        (ts, i, all) => i === 0 || tick(ts, mode) !== tick(all[i - 1], mode),
    );
    const move = (e: React.MouseEvent<SVGSVGElement>) => {
        const rect = e.currentTarget.getBoundingClientRect();
        const px = ((e.clientX - rect.left) / rect.width) * W;
        let best = 0;
        t.forEach((ts, i) => {
            if (Math.abs(x(ts) - px) < Math.abs(x(t[best]) - px)) best = i;
        });
        setHover(best);
    };
    const at = hover ?? t.length - 1;

    return (
        <figure className="min-w-0" ref={box}>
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
                width={W}
                height={height}
                className="block max-w-full touch-none"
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
                            className="fill-muted-foreground"
                            fontSize={FONT}
                        >
                            {format(top * f)}
                        </text>
                    </g>
                ))}
                {ticks.map((ts, i) => (
                    <text
                        key={i}
                        x={x(ts)}
                        y={height - 6}
                        textAnchor={
                            i === 0 ? 'start' : i === ticks.length - 1 ? 'end' : 'middle'
                        }
                        className="fill-muted-foreground"
                        fontSize={FONT}
                    >
                        {tick(ts, mode)}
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
