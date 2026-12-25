import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  BACK_TOP_BUTTON_HEIGHT_PX,
  BATCH_BAR_GAP_PX,
} from "./backTop.ts";

// Source-level guards for the update wiring: the repo has no component test
// harness, so the IPC argument shape, event subscription, install-gate flow
// and the badge/prompt surfaces are pinned in source here. Behavioural rules
// live in updateUi.test.ts; the Rust state machine is covered by cargo tests.

const read = (rel: string) =>
  readFileSync(join(import.meta.dirname, "..", rel), "utf8");

const tauri = read("lib/tauri.ts");
const hook = read("hooks/useUpdateStatus.ts");
const app = read("App.tsx");
const about = read("components/settings/AboutSection.tsx");
const modal = read("components/settings/SettingsModal.tsx");
const sidebar = read("components/Sidebar.tsx");
const prompt = read("components/UpdatePrompt.tsx");
const overlay = read("components/UpdateInstallingOverlay.tsx");
const confirm = read("components/ConfirmDialog.tsx");
const shell = read("styles/shell.css");
const components = read("styles/components.css");

test("IPC wrappers call the four update commands with the expected argument names", () => {
  assert.match(tauri, /getUpdateStatus: \(\) => invoke<UpdateStatus>\("get_update_status"\)/);
  assert.match(tauri, /checkUpdate: \(\) => invoke<UpdateStatus>\("check_update"\)/);
  assert.match(
    tauri,
    /startUpdateDownload: \(\) => invoke<UpdateStatus>\("start_update_download"\)/,
  );
  // The Rust command takes `force: bool`; Tauri forwards the object key as-is.
  assert.match(
    tauri,
    /installUpdate: \(force: boolean\) =>\s*invoke<InstallOutcome>\("install_update", \{ force \}\)/,
  );
  assert.match(
    tauri,
    /discardUpdate: \(\) => invoke<UpdateStatus>\("discard_update"\)/,
  );
});

test("the update hook subscribes once through the listener bag and drops stale responses", () => {
  assert.match(hook, /listen<UpdateStatus>\(UPDATE_STATUS_EVENT,/);
  assert.match(hook, /const bag = createListenerBag\(\)/);
  assert.match(hook, /\.then\(\(unlisten\) => bag\.track\(unlisten\)\)/);
  assert.match(hook, /bag\.dispose\(\)/);
  assert.match(hook, /void refresh\(\)/, "mount fetches the initial snapshot");
  // Revision guard: an older snapshot may not overwrite a newer one.
  assert.match(hook, /const lastRevisionRef = useRef\(-1\);/);
  assert.match(
    hook,
    /const applyStatus = useCallback\(\(next: UpdateStatus\) => \{\s*if \(next\.revision < lastRevisionRef\.current\) \{\s*return;\s*\}\s*lastRevisionRef\.current = next\.revision;\s*setStatus\(next\);/,
  );
  assert.match(hook, /toast\.error\("检查更新失败", \{ description: toErrorMessage\(err\) \}\)/);
  assert.match(hook, /toast\.error\("下载更新失败", \{ description: toErrorMessage\(err\) \}\)/);
  // Every path that applies a snapshot goes through applyStatus: refresh,
  // the event listener, and command responses (runAndApply).
  const refreshStart = hook.indexOf("const refresh = useCallback");
  const effectStart = hook.indexOf("useEffect(() => {");
  const runStart = hook.indexOf("const runAndApply = useCallback");
  const checkStart = hook.indexOf("const check = useCallback");
  assert.ok(
    refreshStart > 0 &&
      effectStart > refreshStart &&
      runStart > effectStart &&
      checkStart > runStart,
  );
  assert.match(hook.slice(refreshStart, effectStart), /applyStatus\(next\);/);
  assert.match(
    hook.slice(effectStart, runStart),
    /if \(cancelled\) return;\s*applyStatus\(event\.payload\);/,
  );
  assert.match(
    hook.slice(runStart, checkStart),
    /const next = await call\(\);\s*applyStatus\(next\);/,
    "command responses must apply through the revision guard",
  );
  // Event guard and unmount cleanup are pinned as well.
  assert.match(hook, /return \(\) => \{\s*cancelled = true;\s*bag\.dispose\(\);\s*\};/);
});

test("About wires each update action to the controller and gates the switch on support", () => {
  assert.match(about, /const copy = describeUpdate\(status\)/);
  assert.match(about, /await update\.check\(\)/);
  assert.match(about, /await update\.download\(\)/);
  assert.match(
    about,
    /onClick=\{\(event\) => void runAction\("install", event\.currentTarget\)\}/,
    "the install button must pass itself as the confirm-dialog opener",
  );
  assert.match(
    about,
    /onClick=\{\(event\) => void runAction\("retry", event\.currentTarget\)\}/,
    "the retry button must pass itself so an install retry can restore focus",
  );
  // The install branch itself must forward the opener, not only the retry
  // branch: the whole-file match could be satisfied by retry alone.
  const actionStart = about.indexOf("const runAction = useCallback(");
  const retryStart = about.indexOf('if (action === "retry")', actionStart);
  assert.ok(actionStart > 0 && retryStart > actionStart);
  const installBlock = about.slice(actionStart, retryStart);
  assert.match(
    installBlock,
    /if \(action === "install"\) \{\s*onRequestInstall\(opener\);\s*return;/,
    "the install branch must forward its opener to onRequestInstall",
  );
  // Retry dispatches on the recorded failure kind; the download fallback is
  // pinned inside the retry branch itself, not just anywhere in the file.
  const checkBranch = about.indexOf('if (action === "check")', retryStart);
  assert.ok(checkBranch > retryStart);
  const retryBlock = about.slice(retryStart, checkBranch);
  assert.match(retryBlock, /status\.errorKind === "install"\) \{\s*onRequestInstall\(opener\);/);
  assert.match(retryBlock, /status\.errorKind === "check"\) \{\s*await update\.check\(\);/);
  assert.match(
    retryBlock,
    /await update\.download\(\);/,
    "a download failure retry must call update.download",
  );
  assert.match(
    about,
    /draft\.patch\(\{ auto_update_enabled: !settings\.auto_update_enabled \}\)/,
  );
  assert.match(about, /disabled=\{!settings \|\| !status\?\.supported\}/);
  assert.match(
    about,
    /const autoUpdateOn =\s*\(settings\?\.auto_update_enabled \?\? false\) && status\?\.supported === true;/,
    "an unsupported install must never render the switch as on",
  );
  assert.match(about, /showUpdateNotes\(status\)/);
  assert.match(about, /className="settings-hint warn">\{copy\.hint\}/);
  assert.match(
    about,
    /<p className="settings-hint">\s*\{unsupportedUpdateHint\(status\)\}\s*<\/p>/,
    "unsupported installs explain the disabled switch without implying a new version",
  );
});

test("About offers a manual cancel/discard action while auto-update is off", () => {
  assert.match(
    about,
    /const discardAction = discardUpdateAction\(\s*status,\s*settings\?\.auto_update_enabled \?\? null,\s*\);/,
  );
  assert.match(about, /data-action="discard-update"/);
  assert.match(about, /discardUpdateLabel\(discardAction\)/);
  const start = about.indexOf("function discardUpdate() {");
  assert.ok(start > 0, "discardUpdate handler missing");
  const end = about.indexOf("\n  }", start);
  assert.match(
    about,
    /data-action="discard-update"[\s\S]{0,160}?onClick=\{discardUpdate\}/,
    "the discard button must be wired to its handler",
  );
  const block = about.slice(start, end);
  assert.match(
    block,
    /void update\.discard\(\);/,
    "discard must call the backend cancel/discard command without touching the switch",
  );
  assert.match(hook, /api\.discardUpdate\(\)/);
});

test("SettingsModal passes the draft and update controller into About", () => {
  const aboutBlock = modal.slice(modal.indexOf("<AboutSection"));
  assert.match(aboutBlock, /active=\{section === "about"\}/);
  assert.match(aboutBlock, /draft=\{draft\}/);
  assert.match(aboutBlock, /update=\{update\}/);
  assert.match(aboutBlock, /onRequestInstall=\{onRequestInstall\}/);
});

test("App gates install on the backend outcome and confirms blocked restarts", () => {
  assert.match(app, /const outcome = await installUpdate\(false\);/);
  assert.match(app, /setBlockedInstallJobs\(outcome\.activeJobs\);/);
  assert.match(app, /await installUpdate\(true\)/);
  assert.match(app, /<ConfirmDialog[\s\S]{0,600}?title="重启并安装更新？"/);
  assert.match(app, /message=\{restartConfirmMessage\(/);
  assert.match(app, /confirmLabel="仍要重启并安装"/);
  assert.match(app, /cancelLabel="取消"/);
  // Prompt dismissal persists per version.
  assert.match(app, /writeDismissedVersion\(version\);\s*setDismissedVersion\(version\)/);
  assert.match(app, /const \[dismissedVersion, setDismissedVersion\] = useState<string \| null>\(\s*readDismissedVersion,\s*\)/);
  // While the prompt is shown, poll the snapshot so activeJobs stays current;
  // the guard must return early when the prompt is hidden and clean up.
  const pollStart = app.indexOf("if (!promptShown)");
  assert.notEqual(pollStart, -1, "prompt polling guard missing");
  const pollEnd = app.indexOf("}, [promptShown, refreshUpdate]);", pollStart);
  assert.notEqual(pollEnd, -1);
  const pollBlock = app.slice(pollStart, pollEnd);
  assert.match(pollBlock, /return;\s*\}\s*\/\//, "polling returns early when hidden");
  assert.match(pollBlock, /window\.setInterval\(\(\) => void refreshUpdate\(\), 5000\)/);
  assert.match(
    pollBlock,
    /return \(\) => window\.clearInterval\(timer\);/,
    "polling interval must be cleared on hide/unmount",
  );
  assert.match(app, /<UpdatePrompt[\s\S]{0,200}?dismissedVersion=\{dismissedVersion\}/);
  assert.match(app, /<UpdateInstallingOverlay visible=\{installing\} \/>/);
  assert.match(app, /updateBadge=\{sidebarBadge\(updateStatus\)\}/);
  // Installing owns focus: modal closes via closeSettings (bumping the
  // settings mirror version), app goes inert, alert dialog mounts.
  assert.match(
    app,
    /if \(installing && settingsModal\.open\) \{\s*closeSettings\(\);/,
  );
  assert.match(app, /inert=\{settingsModal\.open \|\| installing\}/);
  // Opener capture is pinned inside requestInstallAction itself, and the
  // dialog JSX must receive that ref; a call bypassing the capture fails.
  const requestActionStart = app.indexOf(
    "const requestInstallAction = useCallback(",
  );
  const requestActionEnd = app.indexOf(
    "const confirmRestartInstall = useCallback(",
    requestActionStart,
  );
  assert.ok(
    requestActionStart > 0 && requestActionEnd > requestActionStart,
    "requestInstallAction block not found",
  );
  const requestActionBlock = app.slice(requestActionStart, requestActionEnd);
  assert.match(
    requestActionBlock,
    /installOpenerRef\.current =\s*opener \?\?\s*\(document\.activeElement instanceof HTMLElement &&\s*document\.activeElement !== document\.body\s*\? document\.activeElement\s*: null\);/,
    "the confirm dialog opener must be captured before the prompt turns inert (trigger passed explicitly, activeElement fallback)",
  );
  const captureAt = requestActionBlock.search(/installOpenerRef\.current =/);
  const requestAt = requestActionBlock.indexOf("void requestInstall();");
  assert.ok(
    captureAt >= 0 && requestAt > captureAt,
    "the opener must be captured before requestInstall() runs",
  );
  assert.doesNotMatch(
    requestActionBlock.slice(0, captureAt),
    /\bawait\b/,
    "no await may precede the opener capture",
  );
  const confirmStart = app.indexOf("<ConfirmDialog");
  const confirmBlock = app.slice(confirmStart, app.indexOf("/>", confirmStart));
  assert.match(confirmBlock, /open=\{confirmRestartOpen\}/);
  assert.match(
    confirmBlock,
    /opener=\{installOpenerRef\.current\}/,
    "ConfirmDialog must receive the captured trigger as opener",
  );
  assert.match(
    confirm,
    /useModalFocus\(open, panelRef, opener, \(\) => \{/,
    "ConfirmDialog must restore focus to the caller-supplied opener",
  );
  assert.match(app, /onInstall=\{requestInstallAction\}/);
  assert.match(app, /onRequestInstall=\{requestInstallAction\}/);
  // The restart confirmation is single-flight, installable-scoped and self-clearing.
  assert.match(app, /if \(installRequestRef\.current\) \{\s*return;/);
  assert.match(
    app,
    /outcome\.kind === "blocked" &&\s*installableUpdate\(updateStatusRef\.current\)/,
  );
  assert.match(
    app,
    /if \(!installableUpdate\(updateStatus\) && blockedInstallJobs !== null\) \{\s*setBlockedInstallJobs\(null\);/,
  );
  assert.match(app, /const confirmRestartOpen =\s*blockedInstallJobs !== null && installableUpdate\(updateStatus\);/);
  // Install failures are never silent when the About page is closed.
  assert.match(
    app,
    /const installFailed =\s*updateStatus\?\.phase === "error" && updateStatus\.errorKind === "install"/,
  );
  assert.match(app, /if \(installFailed\) \{\s*toast\.error\("安装更新失败"/);
  // Toasts follow the same stacked lift as the bottom-right controls: the
  // prompt offset, then the corner reserve — the batch bar's height, the gap
  // where back-to-top parks above the bar, the lifted button and a gap of its
  // own — measured from the bars on screen (a wrapped notice makes a bar
  // taller than its spacer; see toastReserve.test.ts). The fallback is the
  // spacer-based value, derived from the same numbers so a taller button or
  // bar moves the toast with them.
  const batchBarHeight = Number(
    /\.bili-batch-spacer\s*\{[^}]*height:\s*calc\((\d+)px \+/.exec(read("styles/pages.css"))?.[1],
  );
  assert.equal(batchBarHeight, 57);
  const toastReserve =
    batchBarHeight + BATCH_BAR_GAP_PX + BACK_TOP_BUTTON_HEIGHT_PX + BATCH_BAR_GAP_PX;
  assert.match(
    app,
    new RegExp(
      `offset=\\{\\{\\s*bottom:\\s*"calc\\(var\\(--update-prompt-offset, 0px\\) \\+ var\\(--toast-corner-reserve, ${toastReserve}px\\)\\)",?\\s*\\}\\}`,
    ),
  );
  assert.match(
    app,
    /import \{ toastCornerReserve \} from "\.\/lib\/toastReserve";/,
    "App must derive the reserve from the helper whose default is pinned in toastReserve.test.ts",
  );
  assert.doesNotMatch(
    app,
    /promptShown \? \{ bottom:/,
    "a fixed lift only while the prompt shows leaves the bars covered otherwise",
  );
  // Toasts drop below the installing overlay while it is up, leave the tab
  // order and accessibility tree (so sonner's Alt+T cannot focus them), and
  // the prompt card leaves the accessibility tree while the settings modal is open.
  assert.match(app, /style=\{installing \? \{ zIndex: 1000 \} : undefined\}/);
  assert.match(
    app,
    /<div\s+inert=\{installing \|\| undefined\}\s+aria-hidden=\{installing \|\| undefined\}\s*>\s*<Toaster/,
  );
  assert.match(app, /suppressed=\{settingsModal\.open \|\| confirmRestartOpen\}/);
});

test("Sidebar renders the badge only on the 关于 row and keeps the row the single control", () => {
  assert.match(sidebar, /const badge = entry\.id === "about" \? updateBadge : null/);
  assert.match(sidebar, /<span className="nav-badge" title=\{badge\.title\}>\s*\{badge\.text\}\s*<\/span>/);
  assert.match(sidebar, /updateBadge: UpdateBadge \| null/);
  // Screen readers only get the accessible name, so the badge state must be
  // folded into it (the nested span title is not reliably announced).
  assert.match(
    sidebar,
    /aria-label=\{badge \? `\$\{entry\.label\}，\$\{badge\.title\}` : entry\.label\}/,
  );
});

test("prompt card and installing overlay render their pinned copy and actions", () => {
  assert.match(
    prompt,
    /const visible = status !== null && promptVisible\(status, dismissedVersion\);/,
  );
  assert.match(prompt, /if \(!status \|\| !visible\) \{\s*return null;/);
  // Mount/unmount is announced after commit so floating corner controls can
  // re-measure around the card (see backTop.test.ts).
  assert.match(
    prompt,
    /window\.dispatchEvent\(\s*new CustomEvent<boolean>\(UPDATE_PROMPT_CHANGE_EVENT, \{ detail: true \}\),?\s*\);/,
  );
  assert.match(
    prompt,
    /window\.dispatchEvent\(\s*new CustomEvent<boolean>\(UPDATE_PROMPT_CHANGE_EVENT, \{ detail: false \}\),?\s*\);/,
  );
  assert.match(
    prompt,
    /className="update-prompt"\s+ref=\{cardRef\}/,
    "the measured card must be the rendered prompt element",
  );
  assert.match(
    prompt,
    /root\.style\.setProperty\("--update-prompt-offset", `\$\{height \+ 28\}px`\);/,
    "the prompt publishes its measured height so bottom controls can clear it",
  );
  assert.match(
    prompt,
    /root\.style\.removeProperty\("--update-prompt-offset"\);/,
  );
  assert.match(prompt, /新版本 v\{version\} 已下载/);
  assert.match(prompt, /重启应用以完成更新。/);
  assert.match(prompt, /onClick=\{\(\) => onLater\(version\)\}/);
  assert.match(
    prompt,
    /onClick=\{\(event\) => onInstall\(event\.currentTarget\)\}/,
    "the prompt install button must pass itself as the opener (WebKit click blur)",
  );
  assert.match(prompt, /promptJobsWarning\(status\.activeJobs\)/);
  assert.match(prompt, /inert=\{suppressed \|\| undefined\}/);
  assert.match(prompt, /aria-hidden=\{suppressed \|\| undefined\}/);
  assert.match(overlay, /正在重启并安装更新…/);
  assert.match(overlay, /应用即将关闭，完成后会自动重新打开。/);
  assert.match(overlay, /role="alertdialog"/);
  assert.match(overlay, /aria-modal="true"/);
  // The initial focus must precede the Tab trap's own focus call, or the
  // trap's identical expression would mask a missing initial focus.
  assert.match(
    overlay,
    /cardRef\.current\?\.focus\(\);\s*const keepFocus/,
    "the overlay must focus its dialog before installing the Tab trap",
  );
  // On failure the overlay unmounts and hands focus to a focusable opener or 关于.
  assert.match(overlay, /restorableFocusTarget\(previous, document,/);
  assert.match(overlay, /querySelector<HTMLElement>\('\[data-nav="about"\]'\)/);
  // The fallback resolves only while the Sidebar keeps emitting that
  // attribute on the about row: pin the producer too, so a renamed or dropped
  // data-nav fails here instead of leaving a failed install's focus on body.
  assert.match(sidebar, /\{ id: "about", section: "about", label: "关于"/);
  assert.match(
    sidebar,
    /function renderFootItem[\s\S]*?data-nav=\{entry\.id\}/,
    "the foot rows (including 关于) must carry data-nav={entry.id}",
  );
  // No tabbable controls exist in the overlay: a document-level Tab trap
  // keeps focus on the dialog even after a click off the card.
  assert.match(overlay, /document\.addEventListener\("keydown", keepFocus, true\)/);
  assert.match(
    overlay,
    /if \(event\.key === "Tab"\) \{\s*event\.preventDefault\(\);\s*cardRef\.current\?\.focus\(\);/,
  );
  assert.match(overlay, /document\.removeEventListener\("keydown", keepFocus, true\)/);
});

test("badge and overlay CSS keep their anchors, materials and stacking order", () => {
  const badge = shell.slice(
    shell.indexOf(".nav-badge {"),
    shell.indexOf("}", shell.indexOf(".nav-badge {")) + 1,
  );
  assert.match(badge, /background: var\(--blue-soft\);/);
  assert.match(badge, /color: var\(--blue-ink\);/);
  assert.match(badge, /margin-left: auto;/);
  // The rail dot rule must outrank the rail rule hiding nav-item spans.
  assert.match(shell, /\.sidebar-inner\.rail \.nav-item > \.nav-badge \{/);
  const railDot = shell.slice(
    shell.indexOf(".sidebar-inner.rail .nav-item > .nav-badge {"),
    shell.indexOf("}", shell.indexOf(".sidebar-inner.rail .nav-item > .nav-badge {")) + 1,
  );
  assert.match(railDot, /display: block;/);
  assert.match(railDot, /top: 4px;/);
  assert.match(railDot, /right: 4px;/);
  assert.match(railDot, /width: 6px;/);
  assert.match(railDot, /height: 6px;/);
  assert.match(railDot, /background: var\(--blue\);/);
  // Prompt floats over content but under the settings modal (1000) and toasts;
  // the installing overlay covers the settings modal too.
  const promptZ = components.match(/\.update-prompt \{[^}]*z-index: (\d+);/);
  assert.ok(promptZ && Number(promptZ[1]) < 1000, "prompt stays below the settings modal");
  const overlayZ = components.match(/\.update-installing \{[^}]*z-index: (\d+);/);
  assert.ok(overlayZ && Number(overlayZ[1]) > 1000, "installing overlay sits above the settings modal");
  assert.match(components, /\.update-installing \{[^}]*background: var\(--mask\);/);
  assert.match(components, /\.update-installing-card \{[^}]*background: var\(--modal-bg\);/);
  assert.match(components, /\.update-spin \{\s*animation: icon-spin/);
  // The disabled switch (deb installs, debug builds) must look disabled.
  const disabledSwitch = components.match(/\.switch:disabled \{[^}]*\}/);
  assert.ok(disabledSwitch, ".switch:disabled rule missing");
  assert.match(disabledSwitch[0], /opacity: 0\.5;/);
  assert.match(disabledSwitch[0], /cursor: not-allowed;/);
});
