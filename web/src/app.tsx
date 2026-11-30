import { LogOut, RefreshCw, ShieldCheck, User, WifiOff, Workflow } from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { BrowserRouter, Outlet, Route, Routes, useNavigate } from 'react-router';
import { Callout, SessionExpired, useSessionGuard } from '@/components/network-ui';
import { AppDrawer } from '@/components/app-drawer';
import { SignedOut } from '@/components/signed-out';
import { Button } from '@/components/ui/button';
import { Skeleton } from '@/components/ui/skeleton';
import { Toaster } from '@/components/ui/sonner';
import * as loaders from '@/lib/loaders';
import { FlowRoute, MeProvider, useMe } from '@/lib/page-data';
import { useConnection } from '@/lib/connection';
import { bindNavigate, router } from '@/lib/router';
import { fetchMe, markSignedIn, nav, ping, signOut, type Me } from '@/lib/session';
import FlowAlerts from '@/pages/alerts';
import FlowEvents from '@/pages/events';
import FlowJobs from '@/pages/jobs';
import FlowLiveLines from '@/pages/live-lines';
import FlowOverview from '@/pages/overview';
import FlowPipeline from '@/pages/pipeline';
import FlowPipelines from '@/pages/pipelines';
import FlowRegister from '@/pages/register';
import FlowRepositories from '@/pages/repositories';
import FlowRepository from '@/pages/repository';
import FlowRun from '@/pages/run';
import FlowRunner from '@/pages/runner';
import FlowRunners from '@/pages/runners';
import FlowSchedules from '@/pages/schedules';
import FlowSecrets from '@/pages/secrets';
import FlowWebhooks from '@/pages/webhooks';

/** The strip on top: the brand, who you are (name and role), Sign out */
export function Header() {
    const me = useMe();
    const [busy, setBusy] = useState(false);

    return (
        <header className="flex items-center justify-between gap-2 border-b bg-card px-4 py-2.5 md:px-6">
            <a href="/" className="flex shrink-0 items-center gap-2 text-sm font-semibold whitespace-nowrap">
                <span className="grid size-8 place-items-center rounded-xl bg-[#f38a35] text-[#1b1d21]">
                    <Workflow className="size-4" />
                </span>
                <span>
                    Radiance Flow
                    <span className="hidden text-xs font-normal text-muted-foreground sm:block">
                        Jobs, pipelines and runners
                    </span>
                </span>
            </a>
            {me && (
                <div className="flex min-w-0 items-center gap-2" data-test="who">
                    <AppDrawer />
                    <span className="flex min-w-0 items-center gap-2 text-sm">
                        <User className="size-4 shrink-0 text-muted-foreground" />
                        <span className="max-w-16 truncate font-medium min-[480px]:max-w-32 sm:max-w-56">{me.name}</span>
                        <span
                            className="inline-flex shrink-0 items-center gap-1 rounded-full border bg-muted px-2 py-0.5 text-xs font-medium text-muted-foreground"
                            data-test="role"
                        >
                            <ShieldCheck className="size-3" />
                            {me.role === 'owner' ? 'Owner' : 'Staff'}
                        </span>
                    </span>
                    <Button
                        size="sm"
                        variant="outline"
                        className="shrink-0"
                        aria-label="Sign out"
                        title="Sign out"
                        disabled={busy}
                        onClick={() => {
                            setBusy(true);
                            void signOut();
                        }}
                    >
                        <LogOut className="size-4" /> <span className="hidden min-[480px]:inline">Sign out</span>
                    </Button>
                </div>
            )}
        </header>
    );
}

const manila = (ms: number): string =>
    new Date(ms).toLocaleTimeString('en-US', { hour: 'numeric', minute: '2-digit', timeZone: 'Asia/Manila' });

/**
 * Flow dropped after the page loaded: the last data stays on screen, this says so and keeps trying (every 5 s, and
 * on the button). It goes away by itself when Flow answers again.
 */
export function OfflineNotice() {
    const c = useConnection();
    const [busy, setBusy] = useState(false);

    // Flow still there? (a page that doesn't poll learns here too)
    useEffect(() => {
        const t = setInterval(() => void ping(), 10_000);

        return () => clearInterval(t);
    }, []);

    // while it is down, read the visible data again every 5 s
    useEffect(() => {
        if (!c.down) {
            return;
        }

        const t = setInterval(() => void router.reload(), 5000);

        return () => clearInterval(t);
    }, [c.down]);

    // before anything was ever shown, the page's own "Flow is unreachable" state is the only message
    if (!c.down || c.lastOk === null) {
        return null;
    }

    return (
        <div className="px-4 pt-4 md:px-6" data-test="flow-offline-notice">
            <Callout tone="warn" icon={WifiOff} title="Flow can’t be reached">
                <p>
                    Showing what it said at {manila(c.lastOk)}; trying again…
                </p>
                <Button
                    size="sm"
                    variant="outline"
                    className="mt-2 self-start"
                    disabled={busy}
                    onClick={() => {
                        setBusy(true);
                        void router.reload({ onFinish: () => setBusy(false) });
                    }}
                >
                    <RefreshCw className={busy ? 'size-4 animate-spin' : 'size-4'} /> Try again
                </Button>
            </Callout>
        </div>
    );
}

function Layout() {
    const navigate = useNavigate();
    const expired = useSessionGuard();

    useEffect(() => bindNavigate((url, replace) => void navigate(url, { replace })), [navigate]);

    return (
        <div className="min-h-svh bg-background text-foreground">
            <Header />
            {expired && <SessionExpired />}
            <OfflineNotice />
            <main>
                <Outlet />
            </main>
            <Toaster />
        </div>
    );
}

type State =
    | { at: 'loading' }
    | { at: 'in'; me: Me }
    | { at: 'out' }
    | { at: 'unreachable' };

/** Asks who you are before anything else: a 401 shows the "Sign in with Radiance ID" screen */
export function Gate({ children }: { children: (me: Me) => React.ReactNode }) {
    const [state, setState] = useState<State>({ at: 'loading' });
    const [attempt, setAttempt] = useState(0);

    const ask = useCallback(() => {
        setState({ at: 'loading' });
        fetchMe().then(
            (me) => {
                if (me === null) {
                    setState({ at: 'out' });

                    return;
                }

                markSignedIn();
                setState({ at: 'in', me });
            },
            () => setState({ at: 'unreachable' }),
        );
    }, []);

    useEffect(() => {
        ask();
    }, [ask, attempt]);

    if (state.at === 'in') {
        return <>{children(state.me)}</>;
    }

    if (state.at === 'out') {
        return <SignedOut />;
    }

    return (
        <div className="mx-auto flex min-h-svh w-full max-w-lg flex-col justify-center gap-4 p-6">
            {state.at === 'loading' ? (
                <div className="flex flex-col gap-3" aria-busy="true" aria-label="Loading">
                    <Skeleton className="h-8 w-1/2" />
                    <Skeleton className="h-4 w-full" />
                    <Skeleton className="h-4 w-3/4" />
                </div>
            ) : (
                <Callout tone="warn" icon={WifiOff} title="Flow is unreachable">
                    <p data-test="flow-offline">
                        Your browser can’t reach Flow right now. Jobs already in Flow keep running; try again in a
                        moment.
                    </p>
                    <Button size="sm" variant="outline" className="mt-2 self-start" onClick={() => setAttempt((a) => a + 1)}>
                        <RefreshCw className="size-4" /> Try again
                    </Button>
                </Callout>
            )}
        </div>
    );
}

export function AppRoutes() {
    return (
        <Routes>
            <Route element={<Layout />}>
                <Route index element={<FlowRoute loader={loaders.overview} page={FlowOverview} />} />
                <Route
                    path="jobs/:id?"
                    element={<FlowRoute loader={loaders.jobs} page={FlowJobs} scope="jobs" />}
                />
                <Route
                    path="alerts/:id?"
                    element={<FlowRoute loader={loaders.alerts} page={FlowAlerts} scope="alerts" />}
                />
                <Route path="pipelines" element={<FlowRoute loader={loaders.pipelines} page={FlowPipelines} />} />
                <Route path="pipelines/new" element={<FlowRoute loader={loaders.pipelineNew} page={FlowPipeline} />} />
                <Route path="pipelines/:name" element={<FlowRoute loader={loaders.pipeline} page={FlowPipeline} />} />
                <Route path="runs/:id" element={<FlowRoute loader={loaders.run} page={FlowRun} />} />
                <Route path="repositories" element={<FlowRoute loader={loaders.repositories} page={FlowRepositories} />} />
                <Route path="repositories/:owner/:name" element={<FlowRoute loader={loaders.repository} page={FlowRepository} />} />
                <Route path="schedules" element={<FlowRoute loader={loaders.schedules} page={FlowSchedules} />} />
                <Route path="webhooks" element={<FlowRoute loader={loaders.webhooks} page={FlowWebhooks} />} />
                <Route path="secrets" element={<FlowRoute loader={loaders.secrets} page={FlowSecrets} />} />
                <Route path="events" element={<FlowRoute loader={loaders.events} page={FlowEvents} />} />
                <Route path="runners" element={<FlowRoute loader={loaders.runners} page={FlowRunners} />} />
                <Route path="runners/register" element={<FlowRoute loader={loaders.register} page={FlowRegister} />} />
                <Route path="runners/:id" element={<FlowRoute loader={loaders.runner} page={FlowRunner} />} />
                <Route path="live-lines" element={<FlowRoute loader={loaders.liveLines} page={FlowLiveLines} />} />
                <Route path="*" element={<FlowRoute loader={loaders.register} page={NotFound} />} />
            </Route>
        </Routes>
    );
}

function NotFound() {
    return (
        <div className="p-6">
            <Callout tone="info" title="There is nothing at this address">
                <p>
                    <a className="underline" href="/">
                        Go to the overview
                    </a>
                </p>
            </Callout>
        </div>
    );
}

export function App() {
    return (
        <BrowserRouter>
            <Gate>
                {(me) => (
                    <MeProvider value={me}>
                        <AppRoutes />
                    </MeProvider>
                )}
            </Gate>
        </BrowserRouter>
    );
}
