import { router } from '@/lib/router';
import type { ColumnDef } from '@tanstack/react-table';
import { Database, Radio, Users, Zap } from 'lucide-react';
import { DataTable } from '@/components/data-table';
import {
    fBytes,
    fCount,
    FlowShell,
    Unavailable,
} from '@/components/flow/flow-ui';
import type {
    Answer,
    Paged,
    Subscription,
    Topic,
} from '@/components/flow/types';
import { isError, num } from '@/components/flow/types';
import { Button } from '@/components/ui/button';
import flow from '@/lib/routes';

const TOPIC_COLUMNS: ColumnDef<Topic>[] = [
    {
        id: 'name',
        header: 'Topic',
        cell: ({ row }) => (
            <span className="font-medium">{row.original.name}</span>
        ),
    },
    {
        id: 'kind',
        header: 'Kind',
        cell: ({ row }) => {
            const live = row.original.kind === 'TOPIC_KIND_LIVE';

            return (
                <span className="inline-flex items-center gap-1.5 text-sm">
                    {live ? (
                        <Zap className="size-3.5 text-amber-500" />
                    ) : (
                        <Database className="size-3.5 text-sky-500" />
                    )}{' '}
                    {live ? 'Live' : 'Durable'}
                </span>
            );
        },
    },
    {
        id: 'offset',
        header: 'Last offset',
        cell: ({ row }) => fCount(num(row.original.lastOffset)),
    },
    {
        id: 'events',
        header: 'Events, 1 h',
        cell: ({ row }) =>
            `${fCount(num(row.original.events1h))} · ${fBytes(num(row.original.bytes1h))}`,
    },
    {
        id: 'subs',
        header: 'Subscribers',
        cell: ({ row }) => num(row.original.subscribers),
    },
    {
        id: 'lag',
        header: 'Largest lag',
        cell: ({ row }) =>
            num(row.original.lag) > 0 ? fCount(num(row.original.lag)) : '—',
    },
];

const SUB_COLUMNS: ColumnDef<Subscription>[] = [
    {
        id: 'topic',
        header: 'Topic',
        cell: ({ row }) => (
            <span className="font-medium">{row.original.topic}</span>
        ),
    },
    {
        id: 'match',
        header: 'Matches',
        cell: ({ row }) =>
            `${row.original.key ? `key ${row.original.key}` : 'every key'} · ${row.original.type ? `type ${row.original.type}` : 'every type'}`,
    },
    {
        id: 'target',
        header: 'Starts',
        cell: ({ row }) =>
            row.original.pipeline
                ? `pipeline ${row.original.pipeline}`
                : `job ${row.original.job?.name ?? '?'}`,
    },
    { id: 'app', header: 'App', cell: ({ row }) => row.original.app || '—' },
    {
        id: 'on',
        header: 'State',
        cell: ({ row }) => (row.original.enabled === false ? 'off' : 'on'),
    },
];

export default function FlowEvents({
    topic,
    topics,
    subscriptions,
}: {
    topic: string | null;
    topics?: Answer<Paged<Topic>>;
    subscriptions?: Answer<Paged<Subscription>>;
}) {
    return (
        <FlowShell
            title="Events"
            description="Pub/sub between apps. Durable topics keep their events with offsets; live topics (the POS screens) live in memory only."
            waiting={topics === undefined}
        >
            <section className="flex flex-col gap-3">
                <h2 className="flex items-center gap-2 text-base font-medium">
                    <Radio className="size-4" /> Topics
                </h2>
                {isError(topics) ? (
                    <Unavailable answer={topics} />
                ) : (
                    <DataTable
                        page={topics}
                        only={['topics']}
                        columns={TOPIC_COLUMNS}
                        getRowId={(t) => t.name}
                        search={false}
                        noun={['topic', 'topics']}
                        onRowClick={(t) =>
                            router.get(
                                flow.events.url({ query: { topic: t.name } }),
                                {},
                                {
                                    preserveScroll: true,
                                    preserveState: true,
                                    only: ['subscriptions', 'topic'],
                                },
                            )
                        }
                        rowClassName={(t) =>
                            t.name === topic ? 'bg-muted/60' : undefined
                        }
                        empty={
                            <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
                                <Radio className="size-8" />
                                <p className="font-medium text-foreground">
                                    No topics yet
                                </p>
                                <p>
                                    A topic appears when an app first publishes
                                    to it.
                                </p>
                            </div>
                        }
                        renderCard={(t) => (
                            <div className="flex flex-col gap-1 rounded-xl border bg-card p-3 text-sm">
                                <span className="font-medium">{t.name}</span>
                                <span className="text-xs text-muted-foreground">
                                    {t.kind === 'TOPIC_KIND_LIVE'
                                        ? 'Live'
                                        : 'Durable'}{' '}
                                    · offset {num(t.lastOffset)} ·{' '}
                                    {num(t.subscribers)} subscribers
                                </span>
                            </div>
                        )}
                    />
                )}
            </section>
            <section className="flex flex-col gap-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                    <h2 className="flex items-center gap-2 text-base font-medium">
                        <Users className="size-4" /> Subscriptions
                        {topic && (
                            <span className="font-normal text-muted-foreground">
                                to {topic}
                            </span>
                        )}
                    </h2>
                    {topic && (
                        <Button
                            size="sm"
                            variant="outline"
                            onClick={() =>
                                router.get(
                                    flow.events.url(),
                                    {},
                                    {
                                        preserveScroll: true,
                                        preserveState: true,
                                        only: ['subscriptions', 'topic'],
                                    },
                                )
                            }
                        >
                            <Radio className="size-4" /> Show every topic
                        </Button>
                    )}
                </div>
                {isError(subscriptions) ? (
                    <Unavailable answer={subscriptions} />
                ) : (
                    <DataTable
                        page={subscriptions}
                        only={['subscriptions']}
                        columns={SUB_COLUMNS}
                        getRowId={(s) => s.id}
                        search={false}
                        noun={['subscription', 'subscriptions']}
                        empty={
                            <p className="px-4 py-10 text-center text-sm text-muted-foreground">
                                No app is subscribed
                                {topic ? ' to this topic' : ''}.
                            </p>
                        }
                        renderCard={(s) => (
                            <div className="flex flex-col gap-1 rounded-xl border bg-card p-3 text-sm">
                                <span className="font-medium">{s.topic}</span>
                                <span className="text-xs text-muted-foreground">
                                    starts{' '}
                                    {s.pipeline
                                        ? `pipeline ${s.pipeline}`
                                        : `job ${s.job?.name ?? '?'}`}
                                </span>
                            </div>
                        )}
                    />
                )}
            </section>
        </FlowShell>
    );
}
