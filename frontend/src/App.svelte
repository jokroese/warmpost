<script lang="ts">
  import { onMount, tick } from "svelte";
  import ReceiverSetup from "./ReceiverSetup.svelte";
  import PrinterSettings from "./PrinterSettings.svelte";
  import AccountSharing from "./AccountSharing.svelte";
  import AccountEntry, { authClient, pendingCodeKey } from "./AccountEntry.svelte";
  import {
    type ComposerDraft,
    type Submission,
    clearAccountDrafts,
    clearDraft,
    clearPendingSubmission,
    completeSubmission,
    loadDraft,
    saveDraft,
    savePendingSubmission,
  } from "./draftStorage";

  type Screen = "connecting" | "unavailable" | "signed-out" | "needs-name" | "signed-in" | "deletion-pending";
  type Page = "home" | "settings";
  type Session = { csrf_token: string; account_id: string; account_name: string };
  type InvitationPreview = { owner_name: string; expires: number };
  type Recipient = { id: string; name: string; available: boolean };
  type Raster = { height: number; packed: Uint8Array };
  type PreviewRequest = { requestId: number; text: string; name: string; image: string | null };
  type PreviewResult = { requestId: number } & ({ error: string } | (Raster & { png: Uint8Array }));
  type FirmwareStatus = {
    installed_version: string;
    attempted_sequence: number | null;
    attempted_version: string | null;
    outcome: "succeeded" | "rejected" | "failed_trial" | "interrupted" | null;
    reported_at: number;
    watchdog_event_id: string | null;
    watchdog_reset_count: number;
    last_reset_reason: string | null;
    last_progress_stage: string | null;
    last_watchdog_reported_at: number | null;
  };
  type Printer = {
    id: string;
    name: string;
    enabled: boolean;
    last_contact: number | null;
    firmware: FirmwareStatus | null;
  };
  type PrinterToken = Printer & { token: string };
  type Job = {
    id: string;
    printer_id: string;
    printer_name: string;
    recipient_name: string;
    author_name: string;
    created: number;
    state: string;
    detail: string;
    can_cancel: boolean;
    can_resolve: boolean;
  };

  class ApiError extends Error {
    status: number;

    constructor(status: number, message: string) {
      super(message);
      this.status = status;
    }
  }

  const jobLabels: Record<string, string> = {
    queued: "Queued",
    received: "Received by the printer receiver",
    attempting: "Sending to printer",
    sent: "Sent to printer",
    uncertain: "Print outcome uncertain",
    failed: "Delivery failed",
    cancelled: "Cancelled",
    expired: "Expired",
  };
  const dateFormat = new Intl.DateTimeFormat("en-GB", {
    dateStyle: "medium",
    timeStyle: "short",
  });
  const receiverStaleAfterSeconds = 5 * 60;
  const firmwareReportStaleAfterSeconds = 24 * 60 * 60;
  const firmwareOutcomeLabels: Record<NonNullable<FirmwareStatus["outcome"]>, string> = {
    succeeded: "Update succeeded",
    rejected: "Update rejected",
    failed_trial: "Update rolled back",
    interrupted: "Update interrupted",
  };

  function receiverMayBeOffline(printer: Printer) {
    return printer.last_contact === null || Date.now() / 1000 - printer.last_contact > receiverStaleAfterSeconds;
  }

  function firmwareReportMayBeStale(firmware: FirmwareStatus) {
    return Date.now() / 1000 - firmware.reported_at > firmwareReportStaleAfterSeconds;
  }

  let screen: Screen = "connecting";
  let page: Page = "home";
  let settingsVisited = false;
  let currentUrl: URL | null = null;
  let accountName = "";
  let accountId = "";
  let authSubject = "";
  let deletionAccountId = "";
  let accountEvents: BroadcastChannel | null = null;
  let draftAccountId = "";
  let draftDurable = true;
  let needsMemoryConfirmation = false;
  let receiverClaim = "";
  let receiverSetupActive = false;
  const sessionEnded = "Your session ended. Sign in again to continue.";
  const accountDeleted = "This Warmpost account has been deleted.";
  const deletionKey = "warmpost.account-deletion";
  let inviteToken = "";
  let invitation: InvitationPreview | null = null;
  let invitationHeading: HTMLHeadingElement;
  let inviteError = "";
  let inviteCanRetry = false;
  let inviteLoading = false;
  let invitationBusy = false;
  let csrfToken = "";
  let nextSessionRefresh = 0;
  let text = "";
  let name = "";
  let composeHeading: HTMLHeadingElement;
  let settingsHeading: HTMLHeadingElement;
  let jobsHeading: HTMLHeadingElement;
  let recoveryHeading: HTMLHeadingElement;
  let image: string | null = null;
  let imageName = "";
  let imageInput: HTMLInputElement;
  let imageReading = false;
  let imageSelection = 0;
  let rendered: Raster | null = null;
  let previewId = "";
  let previewUrl = "";
  let previewRevision = 0;
  let previewInFlight: number | null = null;
  let queuedPreview: PreviewRequest | null = null;
  let previewTimer: ReturnType<typeof setTimeout> | undefined;
  let previewLoading = false;
  let previewError = "";
  let renderer: Worker | null = null;
  let busy = false;
  let sending = false;
  let sendStatus = "";
  let sendError = "";
  let error = "";
  let notice = "";
  let jobs: Job[] = [];
  let jobsError = "";
  let jobsLoaded = false;
  let jobsRefreshing = false;
  let jobsRequest = 0;
  let printers: Printer[] = [];
  let printersError = "";
  let printersLoaded = false;
  let printersRefreshing = false;
  let printersRequest = 0;
  let connections: Recipient[] = [];
  let receivingPrinterId = "";
  let selectedRecipientIds: string[] = [];
  let connectionsError = "";
  let connectionsLoaded = false;
  let connectionsRefreshing = false;
  let connectionsRequest = 0;
  let selectedPrinterIds: string[] = [];
  let allConnections = false;
  let pendingSubmission: Submission | null = null;
  let managingPrinterId = "";
  let testingPrinterId = "";
  let newPrinterName = "";
  let editingPrinter: { id: string; name: string } | null = null;
  let issuedToken: PrinterToken | null = null;
  let tokenHeading: HTMLHeadingElement;
  let tokenInput: HTMLInputElement;
  let tokenStatus = "";

  $: availableConnections = connections.filter(person => person.available);
  $: missingRecipientIds = selectedRecipientIds.filter(id => id === accountId ? !receivingPrinterId : !allConnections && !availableConnections.some(person => person.id === id));
  $: hasAudience = selectedPrinterIds.length === 0 && missingRecipientIds.length === 0 && (allConnections ? availableConnections.length > 0 || selectedRecipientIds.includes(accountId) : selectedRecipientIds.length > 0);
  $: homeHref = urlForPage(currentUrl, "home");
  $: settingsHref = urlForPage(currentUrl, "settings");
  $: if (screen === "signed-in" && page === "settings") {
    settingsVisited = true;
    void refreshSettings();
  }
  $: if (screen === "signed-in" && page === "home") void refreshHome();
  $: schedulePreview(screen, text, name, image);
  $: if (draftAccountId) {
    void persistDraft(draftAccountId, { text, name, image, imageName, selectedRecipientIds, selectedPrinterIds, allConnections, previewId });
  }

  function urlForPage(url: URL | null, next: Page) {
    if (!url) return next === "settings" ? "/?page=settings" : "/";
    const link = new URL(url);
    if (next === "settings") link.searchParams.set("page", "settings");
    else link.searchParams.delete("page");
    return link.pathname + link.search + link.hash;
  }

  function readPage() {
    currentUrl = new URL(window.location.href);
    page = currentUrl.searchParams.get("page") === "settings" ? "settings" : "home";
  }

  function openPage(next: Page, replace = false, url = new URL(window.location.href)) {
    const href = urlForPage(url, next);
    if (href !== window.location.pathname + window.location.search + window.location.hash) {
      if (replace) window.history.replaceState(window.history.state, "", href);
      else window.history.pushState(null, "", href);
    }
    readPage();
  }

  async function focusPage(focusJobs = false) {
    await tick();
    if (page === "home") composeHeading?.focus();
    else if (focusJobs) jobsHeading?.focus();
    else settingsHeading?.focus();
  }

  function followPage(event: MouseEvent, next: Page, focusJobs = false) {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    openPage(next);
    void focusPage(focusJobs);
  }

  function claimedReceiver() {
    receiverClaim = "";
    try { sessionStorage.removeItem("warmpost.receiver-claim"); } catch { /* Browser storage is optional. */ }
    const url = new URL(window.location.href);
    url.hash = "";
    openPage(page, true, url);
  }

  async function persistDraft(account: string, draft: ComposerDraft) {
    const durable = await saveDraft(account, draft);
    if (account === draftAccountId) draftDurable = durable;
  }

  function errorMessage(failure: unknown) {
    return failure instanceof Error ? failure.message : "Something went wrong. Please try again.";
  }

  async function api(path: string, init: RequestInit = {}, authenticated = true) {
    const token = csrfToken;
    const headers = new Headers(init.headers);
    if (init.body) headers.set("Content-Type", "application/json");
    if (authenticated && init.method && init.method !== "GET") {
      headers.set("X-CSRF-Token", token);
    }
    const response = await fetch("/api" + path, { ...init, headers, cache: "no-store" });
    if (response.ok) return response;
    const body = await response.json().catch(() => ({}));
    const detail = typeof body?.detail === "string" ? body.detail : "Something went wrong. Please try again.";
    if (response.status === 401 && authenticated && token && token === csrfToken) {
      if (detail === accountDeleted) {
        void recoverDeletedAccount(accountId);
        throw new ApiError(401, accountDeleted);
      }
      expireSession();
      throw new ApiError(401, sessionEnded);
    }
    throw new ApiError(response.status, detail);
  }

  async function refreshJobs() {
    const request = ++jobsRequest;
    jobsRefreshing = true;
    try {
      const response = await api("/jobs", { signal: AbortSignal.timeout(15_000) });
      const latest: Job[] = await response.json();
      if (request === jobsRequest) {
        jobs = latest;
        jobsError = "";
        jobsLoaded = true;
      }
    } catch {
      if (request === jobsRequest) {
        jobsError = "Could not refresh the jobs. Warmpost will try again.";
      }
    } finally {
      if (request === jobsRequest) jobsRefreshing = false;
    }
  }

  async function refreshPrinters() {
    const request = ++printersRequest;
    printersRefreshing = true;
    try {
      const signal = AbortSignal.timeout(15_000);
      const [response, receivingResponse] = await Promise.all([api("/printers", { signal }), api("/receiving", { signal })]);
      const receiving: { printer_id: string | null } = await receivingResponse.json();
      const latest: Printer[] = await response.json();
      if (request === printersRequest) {
        printers = latest;
        receivingPrinterId = receiving.printer_id ?? "";
        printersError = "";
        printersLoaded = true;

      }
    } catch {
      if (request === printersRequest) {
        printersError = "Could not refresh the printers. Warmpost will try again.";
      }
    } finally {
      if (request === printersRequest) printersRefreshing = false;
    }
  }

  async function refreshSettings() {
    if (document.hidden) return;
    await Promise.all([
      jobsRefreshing ? undefined : refreshJobs(),
      printersRefreshing ? undefined : refreshPrinters(),
    ]);
  }

  async function refreshHome() {
    if (!document.hidden) await Promise.all([connectionsRefreshing ? undefined : refreshConnections(), printersRefreshing ? undefined : refreshPrinters()]);
  }

  async function startSession(response: Response, moveFocus: boolean) {
    const session: Session = await response.json();
    csrfToken = session.csrf_token;
    accountName = session.account_name;
    accountId = session.account_id;
    try { sessionStorage.removeItem(pendingCodeKey); } catch { /* The form also works without browser storage. */ }
    if (!accountName.trim()) {
      screen = "needs-name";
      return;
    }

    receiverSetupActive = Boolean(receiverClaim);
    try {
      const setup = JSON.parse(localStorage.getItem(`warmpost.receiver-onboarding.${accountId}`) || "null");
      receiverSetupActive ||= Boolean(setup?.printer_id && !setup.confirmed);
    } catch { /* The setup can be started again from Settings. */ }
    const saved = await loadDraft(accountId);
    if (csrfToken !== session.csrf_token || accountId !== session.account_id) return;
    text = saved.draft?.text ?? "";
    name = saved.draft?.name ?? defaultSignature();
    image = saved.draft?.image ?? null;
    imageName = saved.draft?.imageName ?? "";
    selectedRecipientIds = saved.draft?.selectedRecipientIds ?? [];
    selectedPrinterIds = saved.draft?.selectedPrinterIds ?? [];
    allConnections = saved.draft?.allConnections ?? false;
    previewId = saved.draft?.previewId ?? "";
    pendingSubmission = saved.pendingSubmission;
    draftDurable = saved.durable;
    draftAccountId = accountId;
    if (receiverSetupActive && !inviteToken) openPage("settings", true);
    screen = "signed-in";
    if (moveFocus) {
      if (inviteToken && !inviteError) {
        await tick();
        invitationHeading?.focus();
      } else {
        await focusPage();
      }
    }
  }

  function endSession() {
    csrfToken = "";
    draftAccountId = "";
    accountId = "";
    authSubject = "";
    deletionAccountId = "";
    settingsVisited = false;
    sendStatus = "";
    sendError = "";
    draftDurable = true;
    needsMemoryConfirmation = false;
    jobsRequest++;
    jobs = [];
    jobsLoaded = false;
    jobsRefreshing = false;
    jobsError = "";
    printersRequest++;
    printers = [];
    printersLoaded = false;
    printersRefreshing = false;
    printersError = "";
    accountName = "";
    connectionsRequest++;
    connections = [];
    connectionsLoaded = false;
    connectionsRefreshing = false;
    selectedRecipientIds = [];
    receivingPrinterId = "";
    connectionsError = "";
    selectedPrinterIds = [];
    allConnections = false;
    pendingSubmission = null;
    managingPrinterId = "";
    testingPrinterId = "";
    newPrinterName = "";
    editingPrinter = null;
    dismissToken();
    text = "";
    name = "";
    removeImage();
    notice = "";
    screen = "signed-out";
  }

  function expireSession() {
    endSession();
    error = sessionEnded;
  }

  async function refreshAuthSession() {
    nextSessionRefresh = Date.now() + 5 * 60 * 1_000;
    const provider = await authClient.getSession({ fetchOptions: { timeout: 10_000 } }).catch(() => undefined);
    return provider?.data?.user.id ?? "";
  }

  function showDeletionRecovery(subject: string, account = "") {
    authSubject = subject;
    deletionAccountId = account;
    if (!deletionAccountId) {
      try {
        const saved = JSON.parse(sessionStorage.getItem(deletionKey) ?? "null");
        if (saved?.subject === subject && typeof saved.accountId === "string") deletionAccountId = saved.accountId;
      } catch { /* The provider account can still be deleted without browser storage. */ }
    }
    error = "";
    screen = "deletion-pending";
    void tick().then(() => recoveryHeading?.focus());
  }

  async function recoverDeletedAccount(account: string) {
    endSession();
    screen = "connecting";
    const subject = await refreshAuthSession();
    if (subject) showDeletionRecovery(subject, account);
    else screen = "signed-out";
  }

  async function connect(moveFocus = false) {
    screen = "connecting";
    error = "";
    try {
      authSubject = await refreshAuthSession();
      await startSession(await api("/session", {}, false), moveFocus);
    } catch (failure) {
      if (failure instanceof ApiError && failure.status === 401) {
        csrfToken = "";
        if (failure.message === accountDeleted && authSubject) {
          showDeletionRecovery(authSubject);
          return;
        }
        screen = "signed-out";
        if (moveFocus) error = sessionEnded;
      } else {
        screen = "unavailable";
        error = "Couldn’t check your sign-in. Try again.";
      }
    }
  }

  function finishSignIn() {
    void connect(true);
  }

  async function run(action: () => Promise<void>) {
    if (busy) return;
    busy = true;
    notice = "";
    error = "";
    try {
      await action();
    } catch (failure) {
      error = errorMessage(failure);
    } finally {
      busy = false;
    }
  }

  async function refreshConnections() {
    const request = ++connectionsRequest;
    const session = csrfToken;
    connectionsRefreshing = true;
    try {
      const response = await api("/connections", { signal: AbortSignal.timeout(15_000) });
      const latest: Recipient[] = await response.json();
      if (session !== csrfToken || request !== connectionsRequest) return;
      connections = latest;
      connectionsError = "";
      connectionsLoaded = true;
    } catch (failure) {
      if (session === csrfToken && request === connectionsRequest) connectionsError = errorMessage(failure);
    } finally {
      if (request === connectionsRequest) connectionsRefreshing = false;
    }
  }

  async function loadInvitation() {
    if (!inviteToken || inviteLoading) return;
    if (!/^[a-f0-9]{64}$/.test(inviteToken)) {
      inviteError = "This invitation is invalid.";
      return;
    }

    inviteLoading = true;
    inviteError = "";
    inviteCanRetry = false;
    try {
      const response = await api(`/invitations/${encodeURIComponent(inviteToken)}`, {}, false);
      invitation = await response.json();
    } catch (failure) {
      inviteCanRetry = !(failure instanceof ApiError) || failure.status >= 500 || failure.status === 429;
      inviteError = inviteCanRetry ? "Couldn’t load the invitation. Try again." : errorMessage(failure);
    } finally {
      inviteLoading = false;
    }
  }

  function acceptInvitation() {
    return run(async () => {
      invitationBusy = true;
      try {
        const response = await api(`/invitations/${encodeURIComponent(inviteToken)}/accept`, { method: "POST", body: "{}" });
        const person: Recipient = await response.json();
        if (!pendingSubmission) {
          selectedRecipientIds = [person.id];
          allConnections = false;
        }
        const pageUrl = new URL(window.location.href);
        pageUrl.searchParams.delete("invite");
        openPage("home", true, pageUrl);
        inviteToken = "";
        await focusPage();
        await refreshConnections();
        if (pendingSubmission) {
          notice = `Connected to ${person.name}. Check your previous submission before writing a new post.`;
        } else {
          notice = person.available ? `Connected. Write your first post to ${person.name}.` : `Connected to ${person.name}. You can send once they choose a receiving printer.`;
        }
      } finally { invitationBusy = false; }
    });
  }

  function changeAudience() {
    notice = "";
    sendStatus = "";
    sendError = "";
  }

  function defaultSignature() {
    return Array.from(accountName).slice(0, 60).join("");
  }

  function signOut() {
    return run(async () => {
      const account = accountId || deletionAccountId;
      try {
        const { error: signOutError } = await authClient.signOut();
        if (signOutError && signOutError.status !== 401) throw new Error();
      } catch {
        throw new Error("Couldn’t sign out. Try again.");
      }

      draftAccountId = "";
      const cleared = !account || await clearDraft(account);
      endSession();
      if (!cleared) notice = "Signed out. This browser couldn’t confirm removal of the saved draft.";
    });
  }

  async function checkPartialDeletion(account: string) {
    try {
      await api("/session", { signal: AbortSignal.timeout(10_000) }, false);
    } catch (failure) {
      if (failure instanceof ApiError && failure.status === 401 && failure.message === accountDeleted) {
        await recoverDeletedAccount(account);
        return true;
      }
    }
    return false;
  }

  function deleteAccount(finish = false) {
    if (!finish && !window.confirm("Delete your Warmpost account? Your printers, invitations and connections will be removed, and waiting posts will be cancelled. This cannot be undone.")) return;
    return run(async () => {
      const account = accountId || deletionAccountId;
      if (account && authSubject) {
        try {
          sessionStorage.setItem(deletionKey, JSON.stringify({ subject: authSubject, accountId: account }));
        } catch { /* The current tab can still finish deletion. */ }
      }
      const result = await authClient.deleteUser({ fetchOptions: { timeout: 15_000 } }).catch(() => null);
      const deletionError = result?.error;
      if (deletionError?.code === "SESSION_EXPIRED") {
        throw new Error("Sign out and sign in again to confirm account deletion.");
      }
      if (deletionError?.status === 401) {
        expireSession();
        return;
      }
      if (!result?.data?.success) {
        if (!finish && await checkPartialDeletion(account)) return;
        throw new Error("Couldn’t delete your account. Try again.");
      }

      draftAccountId = "";
      const cleared = !account || await clearAccountDrafts(account);
      try {
        sessionStorage.removeItem(deletionKey);
      } catch { /* Browser storage is optional. */ }
      if (account) {
        clearPrinterSetupStorage(account);
        accountEvents?.postMessage(account);
      }
      endSession();
      openPage("home", true);
      notice = cleared ? "Account deleted." : "Account deleted. This browser couldn’t confirm removal of your saved draft.";
    });
  }

  function clearPrinterSetupStorage(account: string) {
    const prefix = `warmpost.receiver-onboarding.${account}`;
    try {
      for (let index = localStorage.length - 1; index >= 0; index--) {
        const key = localStorage.key(index);
        if (key && (key === prefix || key.startsWith(`${prefix}.test.`))) localStorage.removeItem(key);
      }
    } catch { /* Browser storage is optional. */ }
  }

  async function onAccountDeleted({ data }: MessageEvent<unknown>) {
    if (typeof data !== "string" || !data || (data !== accountId && data !== deletionAccountId)) return;
    endSession();
    openPage("home", true);
    const cleared = await clearAccountDrafts(data);
    clearPrinterSetupStorage(data);
    notice = cleared ? "Account deleted." : "Account deleted. This browser couldn’t confirm removal of your saved draft.";
  }

  function updateSignature(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    name = Array.from(input.value).slice(0, 60).join("");
    if (input.value !== name) input.value = name;
    editContent();
  }

  function editContent() {
    previewId = "";
    notice = "";
    error = "";
    sendStatus = "";
    sendError = "";
  }

  function removeImage() {
    imageSelection++;
    imageReading = false;
    image = null;
    imageName = "";
    if (imageInput) imageInput.value = "";
    editContent();
  }

  async function chooseImage(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    if (!file) return;
    input.value = "";
    const selection = ++imageSelection;
    error = "";
    imageReading = false;
    imageReading = true;
    try {
      const bitmap = await createImageBitmap(file);
      let resized: Blob;
      try {
        const scale = Math.min(1, 384 / bitmap.width, 1600 / bitmap.height);
        const canvas = document.createElement("canvas");
        canvas.width = Math.max(1, Math.round(bitmap.width * scale));
        canvas.height = Math.max(1, Math.round(bitmap.height * scale));
        const context = canvas.getContext("2d");
        if (!context) throw new Error("This image could not be read.");
        context.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
        resized = await new Promise<Blob>((resolve, reject) => canvas.toBlob(blob => blob ? resolve(blob) : reject(new Error("This image could not be read.")), "image/png"));
      } finally {
        bitmap.close();
      }
      const result = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(reader.result as string);
        reader.onerror = () => reject(new Error("This image could not be read."));
        reader.readAsDataURL(resized);
      });
      if (selection !== imageSelection) return;
      editContent();
      image = result;
      imageName = file.name;
    } catch (failure) {
      if (selection === imageSelection) error = errorMessage(failure);
    } finally {
      if (selection === imageSelection) imageReading = false;
    }
  }

  function clearPreviewImage() {
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    previewUrl = "";
  }

  function previewFailed(message: string) {
    previewLoading = false;
    previewError = message;
    clearPreviewImage();
  }

  function startRenderer() {
    const worker = new Worker(new URL("./renderer.worker.ts", import.meta.url), { type: "module" });
    worker.onmessage = ({ data }: MessageEvent<PreviewResult>) => {
      if (worker !== renderer || data.requestId !== previewInFlight) return;
      previewInFlight = null;
      if (data.requestId === previewRevision) {
        if ("error" in data) {
          previewFailed(data.error);
        } else {
          clearPreviewImage();
          previewUrl = URL.createObjectURL(new Blob([data.png as BlobPart], { type: "image/png" }));
          rendered = { height: data.height, packed: data.packed };
          previewLoading = false;
        }
      }
      dispatchPreview();
    };
    worker.onerror = () => {
      worker.terminate();
      if (worker !== renderer) return;
      renderer = null;
      if (previewInFlight === previewRevision) previewFailed("Couldn’t start the preview. Try again.");
      previewInFlight = null;
      dispatchPreview();
    };
    return worker;
  }

  function dispatchPreview() {
    if (!queuedPreview || previewInFlight !== null) return;
    const request = queuedPreview;
    queuedPreview = null;
    try {
      renderer ??= startRenderer();
      previewInFlight = request.requestId;
      renderer.postMessage(request);
    } catch {
      renderer?.terminate();
      renderer = null;
      previewInFlight = null;
      previewFailed("Couldn’t start the preview. Try again.");
    }
  }

  function schedulePreview(currentScreen: Screen, postText: string, signature: string, postImage: string | null) {
    clearTimeout(previewTimer);
    const requestId = ++previewRevision;
    queuedPreview = null;
    rendered = null;
    previewError = "";
    previewLoading = currentScreen === "signed-in" && Boolean(postText.trim() || postImage);
    if (!previewLoading) {
      clearPreviewImage();
      return;
    }
    previewTimer = setTimeout(() => {
      queuedPreview = { requestId, text: postText, name: signature, image: postImage };
      dispatchPreview();
    }, 250);
  }

  function encodeRaster(bytes: Uint8Array): string {
    let binary = "";
    for (let offset = 0; offset < bytes.length; offset += 8192) {
      binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
    }
    return btoa(binary);
  }

  function send() {
    const raster = rendered;
    if (!pendingSubmission && (!raster || !hasAudience || imageReading)) return;
    return run(async () => {
      sending = true;
      sendStatus = "";
      sendError = "";
      try {
        await submitDraft(raster);
      } catch (failure) {
        if (screen === "signed-in") sendError = errorMessage(failure);
      } finally {
        sending = false;
      }
    });
  }

  async function submitDraft(raster: Raster | null) {
    const account = accountId;
    const session = csrfToken;
    let submission = pendingSubmission;
    if (!submission) {
      if (!raster) return;
      if (!previewId) {
        const response = await api("/previews", {
          method: "POST",
          signal: AbortSignal.timeout(15_000),
          body: JSON.stringify({ version: 1, height: raster.height, raster: encodeRaster(raster.packed) }),
        });
        const draft: { id: string } = await response.json();
        if (session !== csrfToken) return;
        previewId = draft.id;
      }
      const requested: Submission = {
        recipient_ids: allConnections ? selectedRecipientIds.filter(id => id === accountId) : [...selectedRecipientIds].sort(),
        preview_id: previewId,
        printer_ids: [],
        all: allConnections,
        idempotency_key: crypto.randomUUID(),
      };
      const saved = await savePendingSubmission(account, requested);
      if (session !== csrfToken) return;
      submission = saved.submission;
      pendingSubmission = submission;
      if (submission.idempotency_key !== requested.idempotency_key) {
        sendStatus = "Another tab has a submission to check. Retry that submission first.";
        return;
      }
      if (!saved.durable) {
        draftDurable = false;
        needsMemoryConfirmation = true;
        return;
      }
    }
    needsMemoryConfirmation = false;
    try {
      await api("/jobs", { method: "POST", signal: AbortSignal.timeout(15_000), body: JSON.stringify(submission) });
    } catch (failure) {
      if (session !== csrfToken) return;
      if (failure instanceof ApiError && failure.status < 500 && failure.status !== 408) {
        await clearPendingSubmission(account, submission.idempotency_key);
        if (session !== csrfToken) return;
        pendingSubmission = null;
        if (failure.status === 404) previewId = "";
        await refreshConnections();
        throw failure;
      }
      sendError = "Warmpost could not confirm submission. Retry safely with the same post and recipients.";
      return;
    }
    const durable = await completeSubmission(account, submission.idempotency_key);
    if (session !== csrfToken) return;
    draftDurable = durable;
    pendingSubmission = null;
    selectedPrinterIds = [];
    selectedRecipientIds = [];
    allConnections = false;
    text = "";
    name = defaultSignature();
    removeImage();
    sendStatus = "Post submitted.";
    if (page === "settings") await refreshJobs();
  }

  function returnToDraft() {
    const submission = pendingSubmission;
    if (!needsMemoryConfirmation || !submission) return;
    return run(async () => {
      const session = csrfToken;
      await clearPendingSubmission(accountId, submission.idempotency_key);
      if (session !== csrfToken) return;
      pendingSubmission = null;
      needsMemoryConfirmation = false;
    });
  }

  async function showToken(response: Response) {
    const session = csrfToken;
    const token: PrinterToken = await response.json();
    if (session !== csrfToken) return;
    issuedToken = token;
    tokenStatus = "";
    await tick();
    tokenHeading?.focus();
    await refreshPrinters();
  }

  function dismissToken() {
    issuedToken = null;
    tokenStatus = "";
  }

  async function copyToken() {
    if (!issuedToken) return;
    const token = issuedToken;
    try {
      await navigator.clipboard.writeText(token.token);
      if (issuedToken === token) tokenStatus = "Token copied.";
    } catch {
      if (issuedToken !== token) return;
      tokenInput?.focus();
      tokenInput?.select();
      tokenStatus = "Copy the selected token.";
    }
  }

  function addPrinter(event: SubmitEvent) {
    event.preventDefault();
    const printerName = newPrinterName.trim();
    if (!printerName || issuedToken) return;
    return run(async () => {
      const response = await api("/printers", {
        method: "POST",
        body: JSON.stringify({ name: printerName }),
      });
      newPrinterName = "";
      await showToken(response);
    });
  }

  function updatePrinter(id: string, changes: { name: string } | { enabled: boolean }) {
    return run(async () => {
      await api(`/printers/${id}`, { method: "PATCH", body: JSON.stringify(changes) });
      if ("name" in changes) editingPrinter = null;
      await Promise.all([refreshPrinters(), refreshJobs()]);
    });
  }

  function renamePrinter(event: SubmitEvent) {
    event.preventDefault();
    const printerName = editingPrinter?.name.trim();
    if (editingPrinter && printerName) return updatePrinter(editingPrinter.id, { name: printerName });
  }

  function rotateToken(printer: Printer) {
    if (issuedToken || !window.confirm(`Replace the receiver credential for ${printer.name}? The old credential will stop working immediately. Connections and print settings will stay with this printer.`)) {
      return;
    }
    return run(async () => {
      await showToken(await api(`/printers/${printer.id}/rotate`, {
        method: "POST",
        body: JSON.stringify({}),
      }));
    });
  }

  function deletePrinter(printer: Printer) {
    if (!window.confirm(`Delete ${printer.name}? Waiting posts for this printer will be cancelled. Your connections remain. This cannot be undone.`)) return;
    return run(async () => {
      await api(`/printers/${printer.id}`, { method: "DELETE" });
      if (issuedToken?.id === printer.id) dismissToken();
      managingPrinterId = "";
      if (testingPrinterId === printer.id) testingPrinterId = "";
      await Promise.all([refreshPrinters(), refreshConnections(), refreshJobs()]);
      notice = "Printer deleted.";
    });
  }

  function updateJob(id: string, action: "cancel" | "resolve") {
    return run(async () => {
      await api(`/jobs/${id}/${action}`, { method: "POST" });
      notice = action === "cancel" ? "Job cancelled." : "Job marked as checked. The printer can continue with other posts.";
      await refreshJobs();
    });
  }

  async function startReceiverSetup() {
    receiverSetupActive = true;
    await tick();
    document.getElementById("receiver-setup-title")?.focus();
  }

  function closeReceiverSetup() {
    receiverSetupActive = false;
    openPage("home");
    void focusPage();
  }

  async function closePrinterTest(printerId: string) {
    testingPrinterId = "";
    await tick();
    document.getElementById(`test-print-button-${printerId}`)?.focus();
  }

  onMount(() => {
    if (typeof BroadcastChannel === "function") {
      accountEvents = new BroadcastChannel("warmpost.account-deletion");
      accountEvents.onmessage = onAccountDeleted;
    }
    const pageUrl = new URL(window.location.href);
    const claim = new URLSearchParams(pageUrl.hash.slice(1)).get("receiver");
    try {
      if (claim && /^[a-f0-9]{64}$/.test(claim)) sessionStorage.setItem("warmpost.receiver-claim", JSON.stringify({ code: claim, saved: Date.now() }));
      const pending = JSON.parse(sessionStorage.getItem("warmpost.receiver-claim") || "null");
      if (pending && /^[a-f0-9]{64}$/.test(pending.code) && Date.now() - pending.saved < 30 * 60 * 1000) receiverClaim = pending.code;
    } catch { if (claim && /^[a-f0-9]{64}$/.test(claim)) receiverClaim = claim; }
    inviteToken = pageUrl.searchParams.get("invite") ?? "";
    try {
      if (!pageUrl.searchParams.has("invite")) {
        const saved = JSON.parse(sessionStorage.getItem("warmpost-signin-invitation") ?? "null");
        if (saved && /^[a-f0-9]{64}$/.test(saved.token) && Date.now() - saved.saved < 24 * 60 * 60 * 1000) inviteToken = saved.token;
      }
      sessionStorage.removeItem("warmpost-signin-invitation");
      sessionStorage.removeItem("warmpost-account-setup");
    } catch { /* Invalid or unavailable retry context is ignored. */ }
    pageUrl.searchParams.delete("signin_error");
    if (inviteToken) pageUrl.searchParams.set("invite", inviteToken);
    if (pageUrl.href !== window.location.href) {
      window.history.replaceState(window.history.state, "", pageUrl);
    }
    readPage();
    const onPopState = () => {
      readPage();
      if (screen === "signed-in") void focusPage();
    };
    window.addEventListener("popstate", onPopState);
    if (inviteToken) void loadInvitation();
    void connect();
    let polling = false;
    let pollFailures = 0;
    let nextPollAt = 0;
    let stopped = false;
    async function poll() {
      if (stopped || document.hidden || busy || polling) return;
      if ((screen === "signed-in" || screen === "needs-name") && Date.now() >= nextSessionRefresh) {
        void refreshAuthSession();
      }
      if (screen !== "signed-in" || Date.now() < nextPollAt || jobsRefreshing || printersRefreshing || connectionsRefreshing) return;
      polling = true;
      try {
        const polledPage = page;
        if (polledPage === "settings") await refreshSettings();
        else await refreshConnections();
        const failed = polledPage === "settings" ? jobsError || printersError : connectionsError;
        pollFailures = failed ? pollFailures + 1 : 0;
        nextPollAt = Date.now() + Math.min(60_000, 3_000 * (2 ** pollFailures));
      } finally {
        polling = false;
      }
    }
    function onVisibilityChange() {
      if (document.hidden) return;
      pollFailures = 0;
      nextPollAt = 0;
      void poll();
    }
    document.addEventListener("visibilitychange", onVisibilityChange);
    const timer = setInterval(poll, 3_000);
    return () => {
      stopped = true;
      clearInterval(timer);
      clearTimeout(previewTimer);
      renderer?.terminate();
      clearPreviewImage();
      accountEvents?.close();
      document.removeEventListener("visibilitychange", onVisibilityChange);
      window.removeEventListener("popstate", onPopState);
    };
  });
</script>

<svelte:head>
  <title>{screen === "signed-in" && page === "settings" ? "Settings · Warmpost" : "Warmpost"}</title>
  <meta name="referrer" content="no-referrer" />
</svelte:head>

<header class="app-header">
  {#if screen === "signed-in"}
    <a class="brand" href={homeHref} onclick={(event) => followPage(event, "home")}>Warmpost</a>
    <nav aria-label="Main navigation">
      <a href={homeHref} aria-current={page === "home" ? "page" : undefined} onclick={(event) => followPage(event, "home")}>Home</a>
      <a href={settingsHref} aria-current={page === "settings" ? "page" : undefined} onclick={(event) => followPage(event, "settings")}>Settings</a>
    </nav>
  {:else}
    <h1 class="brand">Warmpost</h1>
  {/if}
</header>
<main>
  {#if error}<p class="app-message" role="alert">{error}</p>{/if}
  {#if notice}<p class="app-message" role="status">{notice}</p>{/if}

  {#if inviteToken}
    <section class="invitation" aria-labelledby="invitation-title">
      <h2 id="invitation-title" tabindex="-1" bind:this={invitationHeading}>Invitation</h2>
      {#if inviteError}
        <p role="alert">{inviteError}</p>
        {#if inviteCanRetry}<button type="button" onclick={loadInvitation}>Retry invitation</button>{/if}
      {:else if invitation}
        <p><strong>{invitation.owner_name}</strong> invited you to send them paper posts.</p>
        {#if screen === "signed-in"}<button type="button" disabled={busy || invitationBusy} onclick={acceptInvitation}>Connect and write a post</button>
        {:else if screen === "signed-out"}<p>Sign in to accept the invitation.</p>
        {:else if screen === "needs-name"}<p>Add your name to continue to the invitation.</p>{/if}
      {:else}<p role="status">Loading invitation…</p>{/if}
    </section>
  {/if}

  {#if screen === "connecting"}
    <p role="status">Connecting…</p>
  {:else if screen === "unavailable"}
    <button type="button" onclick={finishSignIn}>Try again</button>
  {:else if screen === "deletion-pending"}
    <section class="sign-in" aria-labelledby="pending-deletion-title">
      <h2 id="pending-deletion-title" tabindex="-1" bind:this={recoveryHeading}>Finish account deletion</h2>
      <p>Your Warmpost data has been removed. Finish deleting your sign-in account.</p>
      <button type="button" class="primary-button" disabled={busy} onclick={() => deleteAccount(true)}>Finish account deletion</button>
      <button type="button" disabled={busy} onclick={signOut}>Sign out</button>
    </section>
  {:else if screen === "signed-out" || screen === "needs-name"}
    {#if receiverClaim}<p>Your receiver is connected. Sign in to link it to your account and finish setup.</p>{/if}
    {#key screen}
      <AccountEntry
        needsName={screen === "needs-name"}
        signingOut={busy}
        onAuthenticated={finishSignIn}
        onSessionExpired={expireSession}
        onSignOut={signOut}
      />
    {/key}
  {:else}
    <div class="page" hidden={page !== "home"}>
      <h1 tabindex="-1" bind:this={composeHeading}>Write a post</h1>
      <div class="workspace">
        <fieldset class="compose-fields" aria-label="Post content" disabled={busy || pendingSubmission !== null}>
          <label for="message">Text</label>
          <textarea id="message" rows="7" bind:value={text} oninput={editContent}></textarea>
          <label for="name">From</label>
          <input id="name" maxlength="60" value={name} oninput={updateSignature} autocomplete="off" />
          <div class="image-field">
            <input id="photo" type="file" accept="image/jpeg,image/png,image/webp" aria-label="Post image" bind:this={imageInput} onchange={chooseImage} hidden />
            <button type="button" onclick={() => imageInput?.click()}>{imageName ? "Replace image" : "Add image"}</button>
            {#if imageName}
              <button type="button" onclick={removeImage}>Remove image</button>
              <span class="image-name">{imageName}</span>
            {/if}
            {#if imageReading}<span role="status">Reading image…</span>{/if}
          </div>

          <fieldset class="audience">
            <legend>Send to</legend>
            <label class="choice"><input type="checkbox" bind:group={selectedRecipientIds} value={accountId} disabled={!receivingPrinterId && !selectedRecipientIds.includes(accountId)} onchange={changeAudience} /> Myself</label>
            {#if !receivingPrinterId}<p class="field-help">Choose a receiving printer in <a href={settingsHref} onclick={(event) => followPage(event, "settings")}>Settings</a> to print for yourself.</p>{/if}
            <label class="choice"><input type="checkbox" bind:checked={allConnections} disabled={!availableConnections.length && !allConnections} onchange={changeAudience} /> All connections</label>
            {#if allConnections}
              <p class="field-help">Everyone who has allowed you to send and has chosen a receiving printer.</p>
            {:else}
              {#each connections as person (person.id)}
                <label class="choice"><input type="checkbox" bind:group={selectedRecipientIds} value={person.id} disabled={!person.available && !selectedRecipientIds.includes(person.id)} onchange={changeAudience} /> {person.name}</label>
              {/each}
              {#each selectedRecipientIds.filter(id => !connections.some(person => person.id === id)) as id (id)}
                <label class="choice"><input type="checkbox" bind:group={selectedRecipientIds} value={id} onchange={changeAudience} /> Unavailable connection (remove from selection)</label>
              {/each}
            {/if}
            {#if missingRecipientIds.length && !allConnections}
              <p class="field-help" role="status">A selected person is unavailable. Remove them to send to the other recipients.</p>
            {/if}
            {#if connectionsError}<p class="field-help" role="status">Couldn’t refresh connections. Warmpost will try again.</p>{/if}
            {#if connectionsLoaded && !connections.length && !connectionsError && !pendingSubmission}
              <p class="field-help">Accept an invitation from someone to send them posts.</p>
            {/if}
            {#if selectedPrinterIds.length && !pendingSubmission}
              <p class="field-help">This saved draft includes a test printer. You can send a test from <a href={settingsHref} onclick={(event) => followPage(event, "settings")}>Settings</a>. To send this draft to people, remove the old printer selection.</p>
              <button type="button" onclick={() => { selectedPrinterIds = []; changeAudience(); }}>Remove printer selection</button>
            {/if}
          </fieldset>
        </fieldset>

        <section class="preview-panel" aria-labelledby="preview-title">
          <h2 id="preview-title">Print preview</h2>
          {#if previewUrl}
            <!-- svelte-ignore a11y_no_noninteractive_tabindex (The preview strip can be scrolled with the keyboard.) -->
            <div class="preview-scroll" role="region" aria-label="Preview strip" tabindex="0">
              <img class="preview" src={previewUrl} alt="Black-and-white print preview of your post" width="384" />
            </div>
            {#if previewLoading}<p class="field-help">Updating preview…</p>{/if}
          {:else if previewLoading}
            <p class="preview-placeholder">Preparing preview…</p>
          {:else if previewError}
            <p role="alert">{previewError}</p>
            <button type="button" onclick={() => schedulePreview(screen, text, name, image)}>Retry preview</button>

          {/if}
        </section>

        <div class="compose-submit">
          {#if sendStatus}<p role="status">{sendStatus}</p>{/if}
          {#if sendError}<p role="alert">{sendError}</p>{/if}
          {#if needsMemoryConfirmation}
            <p role="alert">Keep this tab open until sending is confirmed.</p>
          {:else if pendingSubmission && !sendStatus && !sendError}
            <p role="status">Submission unconfirmed. Retry to check the same post without sending it twice.</p>

          {/if}
          <button class="primary-button" type="button" disabled={busy || (!pendingSubmission && (!hasAudience || !rendered || imageReading))} onclick={send}>
            {sending ? "Submitting…" : needsMemoryConfirmation ? "Send anyway" : pendingSubmission ? "Retry submission" : "Send post"}
          </button>
          {#if needsMemoryConfirmation}
            <button type="button" disabled={busy} onclick={returnToDraft}>Return to draft</button>
          {/if}
        </div>
      </div>
    </div>

    <div class="page settings-page" hidden={page !== "settings"}>
      <h1 tabindex="-1" bind:this={settingsHeading}>Settings</h1>
      <div class="settings-stack">
        <div class="settings-section">
          {#if receiverSetupActive}
            <ReceiverSetup {api} {accountId} claimCode={receiverClaim} onlinked={refreshPrinters} onclaimed={claimedReceiver} onclose={closeReceiverSetup} />
          {:else}
            <section aria-labelledby="setup-title">
              <h2 id="setup-title">Printer setup</h2>
              <button type="button" onclick={startReceiverSetup}>Set up a printer</button>
            </section>
          {/if}
        </div>

    {#if issuedToken}
      <section class="settings-section" aria-labelledby="printer-token-title">
        <h2 id="printer-token-title" tabindex="-1" bind:this={tokenHeading}>Printer token</h2>
        <p>
          Paste the value into the <code>token</code> field of <code>provisioning.json</code>
          and provision the receiver for {issuedToken.name} over USB. The token is shown only once.
        </p>
        <label for="printer-token">Token</label>
        <input
          id="printer-token"
          readonly
          autocomplete="off"
          spellcheck="false"
          value={issuedToken.token}
          bind:this={tokenInput}
        />
        <button type="button" onclick={copyToken}>Copy token</button>
        <button type="button" onclick={dismissToken}>Done</button>
        {#if tokenStatus}<p role="status">{tokenStatus}</p>{/if}
      </section>
    {/if}

    <section class="settings-section printers" aria-labelledby="printers-title">
      <h2 id="printers-title">Existing printers</h2>
      {#if printersLoaded}
        <label for="receiving-printer">My receiving printer</label>
        <select id="receiving-printer" value={receivingPrinterId} disabled={busy} onchange={(event) => {
          const id = event.currentTarget.value;
          event.currentTarget.value = receivingPrinterId;
          void run(async () => {
            await api("/receiving", { method: "PUT", body: JSON.stringify({ printer_id: id || null }) });
            await refreshPrinters();
            notice = id ? "Receiving printer updated. Your connections stay the same." : "No receiving printer selected. Your connections stay the same.";
          });
        }}>
          <option value="">Not receiving new posts</option>
          {#each printers as printer (printer.id)}<option value={printer.id}>{printer.name}{printer.enabled ? "" : " (disabled; posts will wait)"}</option>{/each}
        </select>
        {#if !receivingPrinterId}<p>Choose or add a printer before people can send you posts. You can still connect with them now.</p>{/if}
      {/if}

      <details><summary>Advanced: manual receiver provisioning</summary>
      <form onsubmit={addPrinter}>
        <label for="new-printer">Printer name</label>
        <input id="new-printer" required bind:value={newPrinterName} disabled={busy || issuedToken !== null} />
        <button type="submit" disabled={busy || issuedToken !== null || !newPrinterName.trim()}>Add printer</button>
      </form>

      </details>
      {#if printersError}<p role="status">{printersError}</p>{/if}
      {#if printers.length}
        <ul>
          {#each printers as printer (printer.id)}
            <li>
              <strong>{printer.name}</strong>{#if !printer.enabled} · Disabled in advanced settings{/if}
              <dl class="printer-contact">
                <dt>Last receiver contact</dt>
                <dd>
                  {#if printer.last_contact !== null}
                    <time datetime={new Date(printer.last_contact * 1000).toISOString()}>
                      {dateFormat.format(printer.last_contact * 1000)}
                    </time>
                    {#if receiverMayBeOffline(printer)}<span class="printer-freshness"> · May be offline</span>{/if}
                  {:else}
                    Never <span class="printer-freshness">· No receiver contact recorded</span>
                  {/if}
                </dd>
              </dl>
              <dl class="printer-firmware">
                <dt>Installed firmware</dt>
                {#if printer.firmware}
                  <dd>{printer.firmware.installed_version}</dd>
                  <dt>Latest update report</dt>
                  <dd>
                    {#if printer.firmware.outcome && printer.firmware.attempted_version}
                      {firmwareOutcomeLabels[printer.firmware.outcome]} · {printer.firmware.attempted_version}
                      {#if printer.firmware.attempted_sequence !== null} (sequence {printer.firmware.attempted_sequence}){/if}
                    {:else}
                      No update attempt reported
                    {/if}
                    <span class="printer-freshness">
                      · Reported <time datetime={new Date(printer.firmware.reported_at * 1000).toISOString()}>
                        {dateFormat.format(printer.firmware.reported_at * 1000)}
                      </time>
                      {#if firmwareReportMayBeStale(printer.firmware)} · Firmware report may be stale{/if}
                    </span>
                  </dd>
                {:else}
                  <dd>No firmware report received yet</dd>
                  <dt>Latest update report</dt>
                  <dd>Unavailable until the receiver reports firmware status</dd>
                {/if}
              </dl>
              {#if printer.firmware && printer.firmware.watchdog_reset_count > 0}
                <p class="printer-watchdog-warning" role="status">
                  Receiver restarted after {printer.firmware.last_reset_reason ?? "an unexpected"} reset
                  ({printer.firmware.watchdog_reset_count} {printer.firmware.watchdog_reset_count === 1 ? "time" : "times"}).
                  {#if printer.firmware.last_progress_stage}
                    Last progress stage: {printer.firmware.last_progress_stage}.
                  {/if}
                  {#if printer.firmware.last_watchdog_reported_at !== null}
                    Reported {dateFormat.format(printer.firmware.last_watchdog_reported_at * 1000)}.
                  {/if}
                </p>
              {/if}
              {#if editingPrinter?.id === printer.id}
                <form onsubmit={renamePrinter}>
                  <label for={`printer-name-${printer.id}`}>Printer name</label>
                  <input id={`printer-name-${printer.id}`} bind:value={editingPrinter.name} required disabled={busy} />
                  <button type="submit" disabled={busy || !editingPrinter.name.trim()}>Save name</button>
                  <button type="button" disabled={busy} onclick={() => (editingPrinter = null)}>Cancel</button>
                </form>
              {:else}
                <button
                  type="button"
                  disabled={busy}
                  onclick={() => (editingPrinter = { id: printer.id, name: printer.name })}
                >
                  Rename
                </button>
              {/if}
              <button type="button" disabled={busy || issuedToken !== null} onclick={() => rotateToken(printer)}>
                Replace receiver credential
              </button>
              <button type="button" disabled={busy} onclick={() => (managingPrinterId = managingPrinterId === printer.id ? "" : printer.id)} aria-expanded={managingPrinterId === printer.id}>Print settings</button>
              <button id={`test-print-button-${printer.id}`} type="button" disabled={busy || !printer.enabled} onclick={() => { testingPrinterId = testingPrinterId === printer.id ? "" : printer.id; }} aria-expanded={testingPrinterId === printer.id}>Test print</button>
              <button type="button" disabled={busy} onclick={() => deletePrinter(printer)}>Delete printer</button>
              <details class="printer-advanced">
                <summary>Advanced printer controls</summary>
                <p class="field-help">For everyday pauses, use Print settings.</p>
                <button type="button" disabled={busy} onclick={() => updatePrinter(printer.id, { enabled: !printer.enabled })}>
                  {printer.enabled ? "Disable printer" : "Enable printer"}
                </button>
              </details>
              {#if managingPrinterId === printer.id}<PrinterSettings printerId={printer.id} {api} />{/if}
              {#if testingPrinterId === printer.id}
                {#key printer.id}
                  <ReceiverSetup
                    {api}
                    {accountId}
                    testPrinter={printer}
                    onlinked={refreshPrinters}
                    onclaimed={claimedReceiver}
                    onclose={() => closePrinterTest(printer.id)}
                  />
                {/key}
              {/if}
            </li>
          {/each}
        </ul>
      {:else if printersLoaded}
        <p>No printers yet.</p>
      {:else if !printersError}
        <p role="status">Loading printers…</p>
      {/if}
    </section>
    <section class="settings-section" aria-labelledby="receiving-title">
      <h2 id="receiving-title">Receive posts</h2>
      {#if settingsVisited}<AccountSharing {api} />{/if}
    </section>

    <section class="settings-section" aria-labelledby="jobs-title">
      <h2 id="jobs-title" tabindex="-1" bind:this={jobsHeading}>Print log</h2>
      {#if jobsError}<p role="status">{jobsError}</p>{/if}
      {#if jobs.length}
        <ul class="log-list">
          {#each jobs as job (job.id)}
            <li>
              <strong>{job.recipient_name || job.printer_name}</strong> · From {job.author_name} ·
              <time datetime={new Date(job.created * 1000).toISOString()}>
                {dateFormat.format(job.created * 1000)}
              </time>
              · {jobLabels[job.state] || job.state}
              {#if job.can_resolve}
                <p>Check whether this post printed.</p>
              {:else if job.detail}
                <p>{job.detail}</p>
              {/if}
              {#if job.can_cancel}
                <button type="button" disabled={busy} onclick={() => updateJob(job.id, "cancel")}>
                  Cancel job
                </button>
              {/if}
              {#if job.can_resolve}
                <p class="field-help">Marking this job as checked closes it permanently and lets the printer continue with other posts.</p>
                <button type="button" disabled={busy} onclick={() => updateJob(job.id, "resolve")}>
                  Mark as checked
                </button>
              {/if}
            </li>
          {/each}
        </ul>
      {:else if jobsLoaded}
        <p>No jobs yet.</p>
      {:else if !jobsError}
        <p role="status">Loading jobs…</p>
      {/if}
    </section>

        <section class="settings-section" aria-labelledby="account-title">
          <h2 id="account-title">Account</h2>
          <p>Signed in as <strong>{accountName}</strong></p>
          <button type="button" disabled={busy} onclick={signOut}>Sign out</button>
          <button type="button" disabled={busy} onclick={() => deleteAccount()}>Delete account</button>
        </section>
      </div>
    </div>
  {/if}
</main>
