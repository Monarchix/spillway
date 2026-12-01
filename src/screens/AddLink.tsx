import { useEffect, useMemo, useState } from "react";
import { motion, AnimatePresence } from "motion/react";
import { AlertTriangle, CheckCircle2 } from "lucide-react";
import { open } from "@tauri-apps/plugin-dialog";

import { api, errorMessage, onScanProgress, type ScanPreview, type TreeNode } from "../api";
import { Button, Card, Field, Input, ErrorBanner, Meta, Page, Skeleton } from "../components/ui";
import { Figure } from "../components/extra";
import { TreePicker, pathsWhere, selectedBytes, selectedCount } from "../components/Tree";
import {
  buildIndex,
  pathsAlreadyPresent,
  summarize,
  type LocalIndex,
} from "../lib/localMatch";
import { bytes } from "../lib/format";
import { listItem } from "../lib/motion";

/**
 * What the Add-link form was holding when you last left it.
 *
 * Switching to Transfers to check on a running job used to throw all of this
 * away — the pasted link, the finished scan, and every folder you had ticked.
 * On a large Drive folder that scan is minutes of enumeration, so the cost of
 * glancing at another tab was starting over.
 *
 * Module-level rather than lifted into App: none of it is App's business, and
 * the alternative is threading eleven more props through two components. Not
 * persisted to disk either — a link half-typed last week is noise, and a stale
 * scan would be worse than no scan.
 */
type Draft = {
  link: string;
  name: string;
  root: string;
  preview: ScanPreview | null;
  /** A Set in the component; an array here so it stays plain data. */
  excluded: string[];
  localIndex: LocalIndex | null;
  checkedPath: string;
};

const emptyDraft = (): Draft => ({
  link: "",
  name: "",
  root: "",
  preview: null,
  excluded: [],
  localIndex: null,
  checkedPath: "",
});

let draft: Draft = emptyDraft();

/** Called once a job exists, so the next visit starts clean. */
function clearDraft() {
  draft = emptyDraft();
}

export function AddLink({
  connected,
  onError,
  onCreated,
  onNeedsSetup,
}: {
  connected: boolean;
  onError: (m: string) => void;
  onCreated: (jobId: number) => void;
  onNeedsSetup: () => void;
}) {
  // Seeded from the draft, so coming back to this screen resumes where you left.
  const [link, setLink] = useState(draft.link);
  const [name, setName] = useState(draft.name);
  const [root, setRoot] = useState(draft.root);
  const [scanning, setScanning] = useState(false);
  const [live, setLive] = useState({ folders: 0, files: 0, bytes: 0, google_docs: 0 });
  const [preview, setPreview] = useState<ScanPreview | null>(draft.preview);
  const [fieldError, setFieldError] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [excluded, setExcluded] = useState<Set<string>>(new Set(draft.excluded));

  // What is already on disk, once the user has asked us to look.
  const [localIndex, setLocalIndex] = useState<LocalIndex | null>(draft.localIndex);
  const [checking, setChecking] = useState(false);
  const [checkedPath, setCheckedPath] = useState(draft.checkedPath);

  // Write the draft back on every render. No dependency list on purpose — these
  // are seven field assignments, cheaper than the array comparison that would
  // decide whether to do them, and getting that list wrong is how a screen
  // silently forgets one field.
  //
  // `scanning`, `checking` and `creating` are deliberately absent: they describe
  // a request that does not survive the unmount, and restoring them would show a
  // spinner for work nothing is doing any more.
  useEffect(() => {
    draft = {
      link,
      name,
      root,
      preview,
      excluded: [...excluded],
      localIndex,
      checkedPath,
    };
  });

  useEffect(() => {
    const un = onScanProgress(setLive);
    return () => {
      un.then((f) => f());
    };
  }, []);

  const scan = async () => {
    if (!connected) return onNeedsSetup();
    if (!link.trim()) return setFieldError("Paste a Google Drive folder or file link.");
    setFieldError(null);
    setPreview(null);
    setExcluded(new Set());
    setLocalIndex(null);
    setLive({ folders: 0, files: 0, bytes: 0, google_docs: 0 });
    setScanning(true);
    try {
      const p = await api.previewLink(link.trim());
      setPreview(p);
      if (!name.trim()) setName(p.tree.children[0]?.name ?? "Drive folder");
      // Sidecar junk starts off. A Mac-uploaded shoot has one per real clip.
      const junk = pathsWhere(p.tree, (n) => n.junk);
      if (junk.length > 0) setExcluded(new Set(junk));
    } catch (e) {
      setFieldError(errorMessage(e));
    } finally {
      setScanning(false);
    }
  };

  const pickFolder = async () => {
    const picked = await open({ directory: true, title: "Where should the files go?" });
    if (typeof picked === "string") setRoot(picked);
  };

  /**
   * Index the destination and deselect everything already present.
   *
   * Independent of the manifest on purpose — the interesting case is a folder
   * filled in by some other tool, which Spillway has no record of.
   */
  const checkExisting = async (folder?: string) => {
    const target = folder ?? root;
    if (!target) return setFieldError("Choose a destination folder first.");
    if (!preview) return;
    setChecking(true);
    setFieldError(null);
    try {
      const entries = await api.scanLocalFolder(target);
      const index = buildIndex(entries);
      setLocalIndex(index);
      setCheckedPath(target);

      // Keep junk off, and add everything the scan proved we already have.
      const next = new Set(pathsWhere(preview.tree, (n) => n.junk));
      for (const p of pathsAlreadyPresent(preview.tree, index)) next.add(p);
      setExcluded(next);
    } catch (e) {
      onError(errorMessage(e));
    } finally {
      setChecking(false);
    }
  };

  const create = async () => {
    if (!root) return setFieldError("Choose a destination folder.");
    setCreating(true);
    try {
      const id = await api.createJob(link.trim(), name, root, [...excluded]);
      // The draft has served its purpose; leaving it would greet the next visit
      // with a link that already has a job.
      clearDraft();
      onCreated(id);
    } catch (e) {
      onError(errorMessage(e));
    } finally {
      setCreating(false);
    }
  };

  const chosenBytes = preview ? selectedBytes(preview.tree, excluded) : 0;
  const chosenCount = preview ? selectedCount(preview.tree, excluded) : 0;
  const summary = useMemo(
    () => (preview && localIndex ? summarize(preview.tree, localIndex) : null),
    [preview, localIndex],
  );

  const counts = preview ?? live;

  return (
    <Page
      title="Add a Drive link"
      meta={
        scanning ? (
          <span className="flex items-center gap-1.5 min-w-0">
            <span className="dot dot-amber breathing" aria-hidden />
            <Meta
              items={[
                "Reading Drive…",
                `${counts.folders.toLocaleString()} folders`,
                `${counts.files.toLocaleString()} files`,
                `${bytes(counts.bytes)} so far`,
              ]}
            />
          </span>
        ) : preview ? (
          <Meta
            items={[
              `${preview.folders.toLocaleString()} folders`,
              `${preview.files.toLocaleString()} files`,
              bytes(preview.bytes),
              preview.google_docs > 0 && `${preview.google_docs.toLocaleString()} Google Docs`,
            ]}
          />
        ) : (
          "Paste a folder or file link, then choose what to download."
        )
      }
      footer={
        // The commit bar stays put under the picker, so the number you press is
        // always the number you just finished adjusting.
        preview && (
          <Card>
            <div className="flex items-center justify-between gap-3">
              <div className="min-w-0 t-body">
                <Figure value={bytes(chosenBytes)} label="selected" />
                <span className="t-caption tnum ml-3">
                  {chosenCount.toLocaleString()} of{" "}
                  {(preview.files + preview.google_docs).toLocaleString()} items
                </span>
              </div>
              <Button
                variant="primary"
                onClick={create}
                loading={creating}
                disabled={!root || chosenCount === 0}
                title={!root ? "Choose where to save first" : undefined}
              >
                Download
              </Button>
            </div>
          </Card>
        )
      }
    >
      <div className="grid gap-2.5">
        <Card>
          <div className="flex gap-2 items-start">
            <div className="flex-1 min-w-0">
              <Field
                label="Google Drive link"
                hint="A folder or file link. Public “anyone with the link” folders work without signing in."
                error={fieldError ?? undefined}
              >
                <Input
                  value={link}
                  onChange={setLink}
                  onEnter={scan}
                  mono
                  placeholder="https://drive.google.com/drive/folders/…"
                />
              </Field>
            </div>
            <div className="pt-[22px]">
              {/* The one blue button until there is something to download. */}
              <Button variant={preview ? "secondary" : "primary"} onClick={scan} loading={scanning}>
                Scan
              </Button>
            </div>
          </div>

          {scanning && (
            <div className="mt-3 flex flex-col gap-1.5" aria-hidden>
              <Skeleton className="h-2.5 w-2/3" />
              <Skeleton className="h-2.5 w-1/2" />
            </div>
          )}

          {preview && (preview.google_docs > 0 || preview.skipped > 0 || preview.errors.length > 0) && (
            <div className="mt-3 pt-3 grid gap-1.5" style={{ borderTop: "1px solid var(--hairline)" }}>
              {preview.google_docs > 0 && (
                <p className="t-caption">
                  Docs, Sheets and Slides have no size until they are converted. They are exported
                  to Office formats and are not counted in the total.
                </p>
              )}
              {preview.skipped > 0 && (
                <p className="t-caption flex items-start gap-1.5">
                  <AlertTriangle
                    size={13}
                    className="mt-px shrink-0"
                    style={{ color: "var(--amber)" }}
                    aria-hidden
                  />
                  {preview.skipped.toLocaleString()} item(s) are visible but not downloadable. They
                  will be skipped, not silently lost.
                </p>
              )}
              {preview.errors.map((e, i) => (
                <ErrorBanner message={e} key={i} />
              ))}
            </div>
          )}
        </Card>

        {preview && (
          <>
            <Card>
              <div className="grid sm:grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-x-4 gap-y-3">
                <Field label="Name" hint="How this appears in your library.">
                  <Input value={name} onChange={setName} />
                </Field>
                <div className="flex gap-2 items-start min-w-0">
                  <div className="flex-1 min-w-0">
                    <Field label="Save to" hint="Files land here with their folder structure intact.">
                      <Input value={root} onChange={setRoot} mono placeholder="Choose a folder…" />
                    </Field>
                  </div>
                  <div className="pt-[22px]">
                    <Button onClick={pickFolder}>Browse</Button>
                  </div>
                </div>
              </div>
            </Card>

            <ExistingCheck
              root={root}
              checking={checking}
              checkedPath={checkedPath}
              index={localIndex}
              summary={summary}
              onCheck={() => checkExisting()}
              onPickAndCheck={async () => {
                const picked = await open({
                  directory: true,
                  title: "Which folder should I search?",
                });
                if (typeof picked === "string") {
                  if (!root) setRoot(picked);
                  await checkExisting(picked);
                }
              }}
            />

            <SelectionPanel
              tree={preview.tree}
              excluded={excluded}
              onChange={setExcluded}
              localIndex={localIndex}
              totalBytes={preview.bytes}
              chosenBytes={chosenBytes}
            />
          </>
        )}
      </div>
    </Page>
  );
}

/**
 * "What have I got already?"
 *
 * Runs against any folder, not just the destination, because footage often
 * arrives on a different drive first.
 */
function ExistingCheck({
  root,
  checking,
  checkedPath,
  index,
  summary,
  onCheck,
  onPickAndCheck,
}: {
  root: string;
  checking: boolean;
  checkedPath: string;
  index: LocalIndex | null;
  summary: ReturnType<typeof summarize> | null;
  onCheck: () => void;
  onPickAndCheck: () => void;
}) {
  return (
    <Card>
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <div className="t-label">Check what you already have</div>
          <p className="t-caption mt-0.5 max-w-lg">
            Searches a folder and every subfolder, marks each file as on disk or missing, and
            deselects the ones you already have, so only what is missing gets downloaded.
          </p>
        </div>
        <div className="flex gap-1.5 shrink-0">
          <Button onClick={onPickAndCheck} loading={checking}>
            Choose folder…
          </Button>
          {root && (
            <Button onClick={onCheck} loading={checking}>
              Search destination
            </Button>
          )}
        </div>
      </div>

      <AnimatePresence>
        {summary && index && (
          <motion.div
            variants={listItem}
            initial="hidden"
            animate="visible"
            exit="exit"
            className="mt-3 pt-3"
            style={{ borderTop: "1px solid var(--hairline)" }}
          >
            <div className="flex flex-wrap items-baseline gap-x-5 gap-y-1 t-body">
              <Figure
                value={(summary.downloaded + summary.elsewhere).toLocaleString()}
                label="already downloaded"
                tone="green"
              />
              <Figure value={summary.missing.toLocaleString()} label="not downloaded" tone="red" />
              {summary.partial > 0 && (
                <Figure value={summary.partial.toLocaleString()} label="incomplete" tone="amber" />
              )}
              <Figure value={bytes(summary.missingBytes)} label="still to fetch" />
            </div>
            <div className="t-caption truncate mt-1 selectable" title={checkedPath}>
              {index.count.toLocaleString()} files found in {checkedPath}
            </div>

            {summary.savedBytes > 0 && (
              <p className="t-caption mt-2.5 flex items-center gap-1.5" style={{ color: "var(--green-text)" }}>
                <CheckCircle2 size={13} aria-hidden />
                {bytes(summary.savedBytes)} already on disk. Deselected, so it will not be
                downloaded again.
              </p>
            )}
            {summary.elsewhere > 0 && (
              <p className="t-caption mt-1.5">
                {summary.elsewhere.toLocaleString()} of those sit in a different folder than Drive
                has them in. Matched by name and exact size, and treated as present.
              </p>
            )}
            {summary.partial > 0 && (
              <p className="t-caption mt-1.5" style={{ color: "var(--amber-text)" }}>
                {summary.partial.toLocaleString()} file(s) are on disk at the wrong size, probably
                a half-finished copy. Those stay selected so they get fetched properly.
              </p>
            )}
          </motion.div>
        )}
      </AnimatePresence>
    </Card>
  );
}

function SelectionPanel({
  tree,
  excluded,
  onChange,
  localIndex,
  totalBytes,
  chosenBytes,
}: {
  tree: TreeNode;
  excluded: ReadonlySet<string>;
  onChange: (next: Set<string>) => void;
  localIndex: LocalIndex | null;
  totalBytes: number;
  chosenBytes: number;
}) {
  const selectAll = () => onChange(new Set());
  const selectNone = () => onChange(new Set(tree.children.map((c) => c.path)));

  const onlyKinds = (kinds: string[]) =>
    onChange(new Set(pathsWhere(tree, (n) => !n.isFolder && !kinds.includes(n.kind))));

  const dropJunk = () => {
    const next = new Set(excluded);
    for (const p of pathsWhere(tree, (n) => n.junk)) next.add(p);
    onChange(next);
  };

  /**
   * Drop everything under a megabyte.
   *
   * A camera folder is mostly thumbnails, sidecar XMPs and proxies, which are
   * thousands of files contributing almost nothing to the total. Each one is
   * still a request against a quota that is counted per file, not per byte —
   * so skipping them is a real speed-up, not just tidiness.
   */
  const dropTiny = () => {
    const next = new Set(excluded);
    for (const p of pathsWhere(tree, (n) => !n.isFolder && n.size < 1024 * 1024)) next.add(p);
    onChange(next);
  };

  const onlyMissing = () => {
    if (!localIndex) return;
    const next = new Set(pathsWhere(tree, (n) => n.junk));
    for (const p of pathsAlreadyPresent(tree, localIndex)) next.add(p);
    onChange(next);
  };

  const pct = totalBytes > 0 ? Math.round((chosenBytes / totalBytes) * 100) : 0;

  return (
    <Card pad={false}>
      <div className="px-3.5 pt-3.5 pb-2.5">
        <div className="flex items-center justify-between gap-3 mb-2.5">
          <span className="t-label">Choose what to download</span>
          <span className="tnum t-caption">
            {bytes(chosenBytes)} of {bytes(totalBytes)} · {pct}%
          </span>
        </div>

        <div className="flex flex-wrap gap-1.5">
          {localIndex && <Chip onClick={onlyMissing} accent>Only what’s missing</Chip>}
          <Chip onClick={selectAll}>All</Chip>
          <Chip onClick={selectNone}>None</Chip>
          <Chip onClick={() => onlyKinds(["video"])}>Video</Chip>
          <Chip onClick={() => onlyKinds(["image"])}>Photos</Chip>
          <Chip onClick={() => onlyKinds(["video", "image", "audio"])}>Media</Chip>
          <Chip onClick={dropJunk}>Drop ._ junk</Chip>
          <Chip onClick={dropTiny}>Skip under 1 MB</Chip>
        </div>
      </div>

      <div style={{ borderTop: "1px solid var(--hairline)" }}>
        <TreePicker root={tree} excluded={excluded} onChange={onChange} localIndex={localIndex} />
      </div>

      <p className="t-caption px-3.5 py-2" style={{ borderTop: "1px solid var(--hairline)" }}>
        Folders left ticked keep collecting files added to them in Drive on later syncs. Unticked
        ones are skipped entirely.
      </p>
    </Card>
  );
}

function Chip({
  children,
  onClick,
  accent,
}: {
  children: React.ReactNode;
  onClick: () => void;
  accent?: boolean;
}) {
  return (
    <button type="button" onClick={onClick} data-accent={accent ? "true" : undefined} className="pressable chip">
      {children}
    </button>
  );
}
