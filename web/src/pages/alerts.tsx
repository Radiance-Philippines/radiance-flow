import type { ColumnDef } from '@tanstack/react-table';
import { BellOff, BellRing, CheckCircle2, ListFilter } from 'lucide-react';
import { useLocation, useNavigate } from 'react-router';
import { DataTable, visitList } from '@/components/data-table';
import { AlertActions, AlertKind, AlertSheet, AlertStatus } from '@/components/flow/alert-detail';
import { fAgo, FlowShell, Unavailable, useFlowLive } from '@/components/flow/flow-ui';
import type { Alert, Answer, Paged } from '@/components/flow/types';
import { isError } from '@/components/flow/types';
import { Pills } from '@/components/pills';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';
import { ALERT_KINDS, plainMessage } from '@/lib/alerts';
import type { AlertState } from '@/lib/loaders';
import flow from '@/lib/routes';

const STATES = [
    { value: 'open', title: 'Open', icon: BellRing },
    { value: 'closed', title: 'Closed', icon: CheckCircle2 },
    { value: 'all', title: 'All', icon: ListFilter },
] as const;

const COLUMNS: ColumnDef<Alert>[] = [
    {
        id: 'kind',
        header: 'Alert',
        cell: ({ row: { original: a } }) => (
            <div className="flex min-w-0 flex-col">
                <AlertKind kind={a.kind} />
                <span className="text-xs text-muted-foreground [overflow-wrap:anywhere]">{a.subject}</span>
            </div>
        ),
    },
    {
        id: 'message',
        header: 'What happened',
        cell: ({ row: { original: a } }) => (
            <span className="line-clamp-2 block text-sm break-words whitespace-normal text-muted-foreground">{plainMessage(a.message)}</span>
        ),
    },
    { id: 'state', header: 'State', cell: ({ row: { original: a } }) => <AlertStatus alert={a} /> },
    {
        id: 'at',
        header: 'Opened',
        cell: ({ row: { original: a } }) => <span className="whitespace-nowrap">{fAgo(a.at)}</span>,
    },
    {
        id: 'actions',
        header: '',
        cell: ({ row: { original: a } }) => <AlertActions alert={a} />,
    },
];

export default function FlowAlerts({
    state,
    kind,
    alerts,
    routeParams,
}: {
    state: AlertState;
    kind: string | null;
    alerts?: Answer<Paged<Alert>>;
    routeParams?: { id?: string };
}) {
    // /alerts/:id is the sheet over the list
    const navigate = useNavigate();
    const { search } = useLocation();
    const openId = routeParams?.id ?? null;
    const known = alerts && !isError(alerts) ? (alerts.data.find((a) => a.id === openId) ?? null) : null;
    const setOpen = (a: Alert | null) =>
        navigate(a === null ? `${flow.alerts.index.url()}${search}` : `${flow.alerts.show.url({ id: a.id })}${search}`);

    // Flow says "an alert opened or closed": the list reads again (and the open sheet with it)
    useFlowLive(['flow.alerts'], { only: ['alerts'], every: 5000 });

    return (
        <FlowShell
            title="Alerts"
            description="Failed jobs, long waits, offline runners, missed schedules and approvals that wait. Pick one to see it in full."
            ownerWhat="close or reopen alerts"
            waiting={alerts === undefined}
        >
            <Pills
                id="flow-alerts-state"
                label="Alert states"
                value={state}
                onChange={(v) => visitList({ state: v === 'open' ? null : v }, { only: ['alerts', 'state'] })}
                items={STATES.map((s) => ({ ...s }))}
            />
            {isError(alerts) ? (
                <Unavailable answer={alerts} />
            ) : (
                <DataTable
                    page={alerts}
                    only={['alerts']}
                    columns={COLUMNS}
                    getRowId={(a) => a.id}
                    searchPlaceholder="Search by subject or message…"
                    noun={['alert', 'alerts']}
                    onRowClick={setOpen}
                    filtersActive={kind !== null}
                    onClearFilters={(reset) => visitList({ ...reset, kind: null }, { only: ['alerts', 'kind'] })}
                    toolbar={
                        <Select
                            value={kind ?? 'all'}
                            onValueChange={(v) => visitList({ kind: v === 'all' ? null : v }, { only: ['alerts', 'kind'] })}
                        >
                            <SelectTrigger className="w-full sm:w-56" aria-label="Kind">
                                <ListFilter className="size-4" />
                                <SelectValue placeholder="All kinds" />
                            </SelectTrigger>
                            <SelectContent>
                                <SelectItem value="all">All kinds</SelectItem>
                                {ALERT_KINDS.map((k) => (
                                    <SelectItem key={k.value} value={k.value}>
                                        {k.label}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                    }
                    empty={
                        <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
                            {state === 'open' ? <CheckCircle2 className="size-8 text-green-600" /> : <BellOff className="size-8" />}
                            <p className="font-medium text-foreground">
                                {state === 'open' ? 'No open alerts' : state === 'closed' ? 'No closed alerts' : 'No alerts yet'}
                            </p>
                            <p>
                                {state === 'open'
                                    ? 'Nothing needs a look. Failed jobs, long waits, offline runners, missed schedules and approvals show here.'
                                    : 'Alerts show here once Flow raises one.'}
                            </p>
                        </div>
                    }
                    renderCard={(a) => (
                        <div
                            role="button"
                            tabIndex={0}
                            onClick={() => setOpen(a)}
                            onKeyDown={(e) => (e.key === 'Enter' || e.key === ' ') && setOpen(a)}
                            className="flex w-full cursor-pointer flex-col gap-1.5 rounded-xl border bg-card p-3 text-left text-sm"
                        >
                            <span className="flex items-center justify-between gap-2">
                                <AlertKind kind={a.kind} />
                                <AlertStatus alert={a} />
                            </span>
                            <span className="text-xs text-muted-foreground [overflow-wrap:anywhere]">{a.subject}</span>
                            <span className="line-clamp-2 text-muted-foreground [overflow-wrap:anywhere]">{plainMessage(a.message)}</span>
                            <span className="flex items-center justify-between gap-2">
                                <span className="text-xs text-muted-foreground">{fAgo(a.at)}</span>
                                <AlertActions alert={a} />
                            </span>
                        </div>
                    )}
                />
            )}
            <AlertSheet id={openId} known={known} onClose={() => setOpen(null)} />
        </FlowShell>
    );
}
