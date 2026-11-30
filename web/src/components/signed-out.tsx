import { LogIn, Workflow } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { signInUrl } from '@/lib/session';

/** The screen for someone with no session (signed out, or the session is gone): one button, Radiance ID does the rest */
export function SignedOut() {
    return (
        <div className="mx-auto flex min-h-svh w-full max-w-md flex-col justify-center gap-6 p-6" data-test="signed-out">
            <div className="flex items-center gap-3">
                <span className="grid size-10 place-items-center rounded-xl bg-[#f38a35] text-[#1b1d21]">
                    <Workflow className="size-5" />
                </span>
                <div>
                    <h1 className="text-lg font-semibold">Radiance Flow</h1>
                    <p className="text-sm text-muted-foreground">Jobs, pipelines and runners</p>
                </div>
            </div>
            <div className="flex flex-col gap-3 rounded-2xl border bg-card p-5">
                <h2 className="text-base font-semibold">You are signed out</h2>
                <p className="text-sm text-muted-foreground">
                    Flow signs people in with Radiance ID. Use the account you use for Radiance everywhere else.
                </p>
                <Button asChild className="self-start">
                    <a href={signInUrl()}>
                        <LogIn className="size-4" /> Sign in with Radiance ID
                    </a>
                </Button>
            </div>
        </div>
    );
}
