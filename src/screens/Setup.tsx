import { useState } from "react";
import { ExternalLink, ShieldCheck, LogOut } from "lucide-react";
import { openUrl } from "@tauri-apps/plugin-opener";

import { api, errorMessage, type SetupStatus } from "../api";
import { Button, Card, Field, Input, ErrorBanner } from "../components/ui";

/**
 * The one-time Google Cloud setup.
 *
 * This is the only part of Spillway that cannot be automated — the credentials
 * belong to the user's own Google account. The wizard keeps it to four steps and
 * calls out the "In production" setting explicitly, because leaving the consent
 * screen in "Testing" silently expires the sign-in every 7 days and is by far the
 * most common way this goes wrong.
 */
export function Setup({
  status,
  onError,
  onDone,
}: {
  status: SetupStatus | null;
  onError: (m: string) => void;
  onDone: () => void;
}) {
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [apiKey, setApiKey] = useState("");
  const [saving, setSaving] = useState(false);
  const [signingIn, setSigningIn] = useState(false);
  const [credError, setCredError] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);

  const saveCreds = async () => {
    setCredError(null);
    setSaving(true);
    try {
      await api.saveClientCredentials(clientId, clientSecret);
      setNote("Credentials saved to Windows Credential Manager.");
      setClientSecret("");
      onDone();
    } catch (e) {
      setCredError(errorMessage(e));
    } finally {
      setSaving(false);
    }
  };

  const signIn = async () => {
    setSigningIn(true);
    try {
      await api.signIn();
      setNote("Signed in. Private and shared folders are now reachable.");
      onDone();
    } catch (e) {
      onError(errorMessage(e));
    } finally {
      setSigningIn(false);
    }
  };

  return (
    <div className="flex-1 overflow-auto p-3">
      <h1 className="t-display mb-3">Connect to Google Drive</h1>

      <div className="grid gap-2 max-w-3xl">
        {note && (
          <div
            className="rounded-md border px-3 py-2 text-sm flex items-center gap-2"
            style={{
              borderColor: "var(--green)",
              background: "color-mix(in srgb, var(--green) 8%, transparent)",
            }}
            role="status"
          >
            <ShieldCheck size={16} aria-hidden />
            {note}
          </div>
        )}

        <Card>
          <div className="flex items-center justify-between">
            <div>
              <div className="t-title">Status</div>
              <div className="t-body text-[var(--fg-secondary)]">
                {status?.signed_in
                  ? "Signed in — private, shared and public folders all work."
                  : status?.has_api_key
                    ? "API key only — public 'anyone with the link' folders work."
                    : "Not connected."}
              </div>
            </div>
            {status?.signed_in && (
              <Button
                onClick={async () => {
                  try {
                    await api.signOut();
                    onDone();
                  } catch (e) {
                    onError(errorMessage(e));
                  }
                }}
              >
                <LogOut size={14} aria-hidden />
                Sign out
              </Button>
            )}
          </div>
        </Card>

        <Card>
          <div className="t-title mb-1">Option A — Public links only</div>
          <p className="t-body text-[var(--fg-secondary)] mb-3">
            Fastest to set up. Works with any folder shared as "anyone with the link". Create an API
            key in the Google Cloud console with the Drive API enabled.
          </p>
          <div className="flex gap-2 items-end">
            <div className="flex-1">
              <Field label="API key" hint="Stored in Windows Credential Manager, never in a file.">
                <Input value={apiKey} onChange={setApiKey} mono placeholder="AIza…" />
              </Field>
            </div>
            <Button
              onClick={async () => {
                try {
                  await api.saveApiKey(apiKey);
                  setNote("API key saved.");
                  setApiKey("");
                  onDone();
                } catch (e) {
                  onError(errorMessage(e));
                }
              }}
            >
              Save key
            </Button>
          </div>
        </Card>

        <Card>
          <div className="t-title mb-1">Option B — Sign in with Google (recommended)</div>
          <p className="t-body text-[var(--fg-secondary)] mb-3">
            Reaches everything: public links, folders shared privately with you, your own Drive, and
            Shared Drives. Takes about ten minutes once.
          </p>

          <ol className="text-sm grid gap-2 mb-4">
            <Step n={1}>
              Create a Google Cloud project (any name will do).
              <LinkOut url="https://console.cloud.google.com/projectcreate" label="Create project" />
            </Step>
            <Step n={2}>
              Enable the <strong>Google Drive API</strong> for it.
              <LinkOut
                url="https://console.cloud.google.com/apis/library/drive.googleapis.com"
                label="Enable Drive API"
              />
            </Step>
            <Step n={3}>
              Open <strong>Google Auth Platform</strong> and press <strong>Get started</strong>.
              Fill in an app name and your email, choose <strong>External</strong> for the
              audience, then agree and create.
              <LinkOut url="https://console.cloud.google.com/auth/overview" label="Auth Platform" />
            </Step>
            <Step n={4}>
              Still in Auth Platform, open <strong>Audience</strong> and press{" "}
              <strong>Publish app</strong> so the status reads <strong>In production</strong>.
              <span className="block mt-0.5" style={{ color: "var(--fg-secondary)" }}>
                Do not skip this. In “Testing” Google expires the sign-in every 7 days and you
                would redo all of this weekly.
              </span>
              <LinkOut url="https://console.cloud.google.com/auth/audience" label="Audience" />
            </Step>
            <Step n={5}>
              Open <strong>Clients</strong> → <strong>Create client</strong> → application type{" "}
              <strong>Desktop app</strong>, then paste both values below. Signing in shows a
              “Google hasn’t verified this app” screen — that is expected for your own app; choose
              Advanced, then continue.
              <LinkOut url="https://console.cloud.google.com/auth/clients" label="Clients" />
            </Step>
          </ol>

          {credError && (
            <div className="mb-3">
              <ErrorBanner message={credError} onDismiss={() => setCredError(null)} />
            </div>
          )}

          <div className="grid gap-2">
            <Field label="Client ID">
              <Input
                value={clientId}
                onChange={setClientId}
                mono
                placeholder="123-abc.apps.googleusercontent.com"
              />
            </Field>
            <Field
              label="Client secret"
              hint="Desktop-app secrets are not truly secret by design; PKCE is what protects the sign-in."
            >
              <Input value={clientSecret} onChange={setClientSecret} mono type="password" />
            </Field>
          </div>

          <div className="mt-3 flex justify-end gap-2">
            <Button onClick={saveCreds} loading={saving} disabled={!clientId || !clientSecret}>
              Save credentials
            </Button>
            <Button
              variant="primary"
              onClick={signIn}
              loading={signingIn}
              disabled={!status?.has_client}
              title={status?.has_client ? undefined : "Save your credentials first"}
            >
              Sign in with Google
            </Button>
          </div>
        </Card>
      </div>
    </div>
  );
}

function Step({ n, children }: { n: number; children: React.ReactNode }) {
  return (
    <li className="flex gap-3">
      <span
        className="shrink-0 grid place-items-center w-5 h-5 rounded-full text-xs font-medium mt-0.5"
        style={{
          background: "color-mix(in srgb, var(--tint) 14%, transparent)",
          color: "var(--tint)",
        }}
        aria-hidden
      >
        {n}
      </span>
      <span className="flex-1">{children}</span>
    </li>
  );
}

function LinkOut({ url, label }: { url: string; label: string }) {
  return (
    <button
      onClick={() => openUrl(url)}
      className="mt-1 inline-flex items-center gap-1 text-xs text-[var(--tint)] hover:underline"
    >
      {label}
      <ExternalLink size={12} aria-hidden />
    </button>
  );
}
