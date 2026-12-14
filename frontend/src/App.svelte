<script lang="ts">
  import { onMount, tick } from "svelte";
  import ReceiverSetup from "./ReceiverSetup.svelte";
  import PrinterSettings from "./PrinterSettings.svelte";
  import AccountSharing from "./AccountSharing.svelte";
  import AccountEntry, { authClient, pendingCodeKey } from "./AccountEntry.svelte";

  type Screen = "connecting" | "unavailable" | "signed-out" | "needs-name" | "signed-in";
  type Session = { csrf_token: string; account_id: string; account_name: string };
  type InvitationPreview = { owner_name: string; expires: number };
  type Recipient = { id: string; name: string; available: boolean };
  type Submission = { recipient_ids: string[]; preview_id: string; printer_ids: string[]; all: boolean; idempotency_key: string };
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
  let accountName = "";
  let accountId = "";
  let receiverClaim = "";
  let receiverSetupActive = false;
  function claimedReceiver() { receiverClaim = ""; try { sessionStorage.removeItem("warmpost.receiver-claim"); } catch {} const url = new URL(window.location.href); url.hash = ""; window.history.replaceState(window.history.state, "", url); }
  const sessionEnded = "Your session ended. Sign in again to continue.";
  let inviteToken = "";
  let invitation: InvitationPreview | null = null;
  let invitationHeading: HTMLHeadingElement;
  let inviteError = "";
  let inviteCanRetry = false;
  let inviteLoading = false;
  let inviteAccepted = false;
  let invitationBusy = false;
  let csrfToken = "";
  let nextSessionRefresh = 0;
  let text = "";
  let name = "";
  let composeHeading: HTMLHeadingElement;
  let image: string | null = null;
  let imageName = "";
  let imageInput: HTMLInputElement;
  let previewHeading: HTMLHeadingElement;
  let rendered: { height: number; packed: Uint8Array } | null = null;
  let previewId = "";
  let previewUrl = "";
  let renderer: Worker;
  let busy = false;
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
  let connectionsRequest = 0;
  let selectedPrinterIds: string[] = [];
  let allConnections = false;
  let pendingSubmission: Submission | null = null;
  let submissionKey = "";
  let managingPrinterId = "";
  let newPrinterName = "";
  let editingPrinter: { id: string; name: string } | null = null;
  let issuedToken: PrinterToken | null = null;
  let tokenHeading: HTMLHeadingElement;
  let tokenInput: HTMLInputElement;
  let tokenStatus = "";

  $: enabledPrinters = printers.filter((printer) => printer.enabled);
  $: destinations = enabledPrinters;
  $: availableConnections = connections.filter(person => person.available);
  $: missingRecipientIds = selectedRecipientIds.filter(id => !availableConnections.some(person => person.id === id));
  $: missingSelectedIds = selectedPrinterIds.filter(id => !destinations.some(printer => printer.id === id));
  $: hasAudience = allConnections ? availableConnections.length > 0 : (selectedPrinterIds.length > 0 || selectedRecipientIds.length > 0) && missingSelectedIds.length === 0 && missingRecipientIds.length === 0;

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

    if (response.status === 401 && authenticated && token && token === csrfToken) {
      expireSession();
      throw new ApiError(401, sessionEnded);
    }

    const body = await response.json().catch(() => ({}));
    throw new ApiError(
      response.status,
      typeof body?.detail === "string" ? body.detail : "Something went wrong. Please try again.",
    );
  }

  async function refreshJobs() {
    const request = ++jobsRequest;
    jobsRefreshing = true;
    try {
      const response = await api("/jobs");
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
      const [response, receivingResponse] = await Promise.all([api("/printers"), api("/receiving")]);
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
    } catch {}
    screen = "signed-in";
    if (moveFocus) {
      await tick();
      if (inviteToken && !inviteError) invitationHeading?.focus();
      else composeHeading?.focus();
    }
    await Promise.all([refreshJobs(), refreshPrinters(), refreshConnections()]);
  }

  function endSession() {
    csrfToken = "";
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
    selectedRecipientIds = [];
    receivingPrinterId = "";
    connectionsError = "";
    selectedPrinterIds = [];
    allConnections = false;
    pendingSubmission = null;
    submissionKey = "";
    managingPrinterId = "";
    newPrinterName = "";
    editingPrinter = null;
    dismissToken();
    text = "";
    name = "";
    removeImage();
    screen = "signed-out";
  }

  function expireSession() {
    endSession();
    error = sessionEnded;
  }

  async function refreshAuthSession() {
    nextSessionRefresh = Date.now() + 5 * 60 * 1_000;
    await authClient.getSession({ fetchOptions: { timeout: 10_000 } }).catch(() => undefined);
  }

  async function connect(moveFocus = false) {
    screen = "connecting";
    error = "";
    try {
      await refreshAuthSession();
      await startSession(await api("/session", {}, false), moveFocus);
    } catch (failure) {
      if (failure instanceof ApiError && failure.status === 401) {
        csrfToken = "";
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
    try {
      const response = await api("/connections");
      const latest: Recipient[] = await response.json();
      if (session !== csrfToken || request !== connectionsRequest) return;
      connections = latest;
      connectionsError = "";
    } catch (failure) {
      if (session === csrfToken && request === connectionsRequest) connectionsError = errorMessage(failure);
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
        selectedRecipientIds = [person.id];
        selectedPrinterIds = [];
        allConnections = false;
        changeAudience();
        inviteAccepted = true;
        const pageUrl = new URL(window.location.href);
        pageUrl.searchParams.delete("invite");
        window.history.replaceState(window.history.state, "", pageUrl);
        inviteToken = "";
        await tick();
        composeHeading?.focus();
        await refreshConnections();
        notice = person.available ? `Connected. Write your first post to ${person.name}.` : `Connected to ${person.name}. You can send once they choose a receiving printer.`;
      } finally { invitationBusy = false; }
    });
  }

  function changeAudience() {
    pendingSubmission = null;
    submissionKey = "";
    notice = "";
  }

  function signOut() {
    return run(async () => {
      try {
        const { error: signOutError } = await authClient.signOut();
        if (signOutError && signOutError.status !== 401) throw new Error();
      } catch {
        throw new Error("Couldn’t sign out. Try again.");
      }

      endSession();
    });
  }

  function invalidate() {
    rendered = null;
    previewId = "";
    pendingSubmission = null;
    submissionKey = "";
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    previewUrl = "";
    notice = "";
    error = "";
  }

  function removeImage() {
    image = null;
    imageName = "";
    if (imageInput) imageInput.value = "";
    invalidate();
  }

  function chooseImage(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    invalidate();
    image = null;
    imageName = "";
    if (!file) return;
    if (file.size > 5 * 1024 * 1024) {
      input.value = "";
      error = "Choose an image up to 5 MB.";
      return;
    }
    return run(async () => {
      const token = csrfToken;
      try {
        const result = await new Promise<string>((resolve, reject) => {
          const reader = new FileReader();
          reader.onload = () => resolve(reader.result as string);
          reader.onerror = () => reject(new Error("This image could not be read."));
          reader.readAsDataURL(file);
        });
        if (token !== csrfToken) return;
        image = result;
        imageName = file.name;
      } catch (failure) {
        input.value = "";
        throw failure;
      }
    });
  }

  function renderPreview(): Promise<{ height: number; packed: Uint8Array; png: Uint8Array }> {
    return new Promise((resolve, reject) => {
      renderer.onmessage = (event: MessageEvent) => {
        if (event.data.error) reject(new Error(event.data.error));
        else resolve(event.data);
      };
      renderer.onerror = () => reject(new Error("The preview renderer could not start. Refresh the page."));
      renderer.postMessage({ text, name, image });
    });
  }

  function encodeRaster(bytes: Uint8Array): string {
    let binary = "";
    for (let offset = 0; offset < bytes.length; offset += 8192) {
      binary += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
    }
    return btoa(binary);
  }

  function preview() {
    return run(async () => {
      const token = csrfToken;
      const raster = await renderPreview();
      if (token !== csrfToken) return;
      if (previewUrl) URL.revokeObjectURL(previewUrl);
      previewUrl = URL.createObjectURL(new Blob([raster.png as BlobPart], { type: "image/png" }));
      rendered = { height: raster.height, packed: raster.packed };
      await tick();
      previewHeading?.focus();
    });
  }

  function send() {
    const raster = rendered;
    if (!raster || (!pendingSubmission && !hasAudience)) return;
    return run(async () => {
      const session = csrfToken;
      if (!previewId) {
        const response = await api("/previews", {
          method: "POST",
          body: JSON.stringify({ version: 1, height: raster.height, raster: encodeRaster(raster.packed) }),
        });
        const draft: { id: string } = await response.json();
        if (session !== csrfToken) return;
        previewId = draft.id;
      }
      if (!submissionKey) submissionKey = crypto.randomUUID();
      const submission = pendingSubmission ?? { recipient_ids: allConnections ? [] : [...selectedRecipientIds].sort(), preview_id: previewId, printer_ids: allConnections ? [] : [...selectedPrinterIds].sort(), all: allConnections, idempotency_key: submissionKey };
      pendingSubmission = submission;
      try {
        await api("/jobs", { method: "POST", body: JSON.stringify(submission) });
      } catch (failure) {
        if (session !== csrfToken) return;
        if (failure instanceof ApiError && failure.status < 500 && failure.status !== 408) {
          pendingSubmission = null;
          await Promise.all([refreshConnections(), refreshPrinters()]);
          throw failure;
        }
        error = "Warmpost could not confirm submission. Retry safely with the same post and audience.";
        return;
      }
      if (session !== csrfToken) return;
      pendingSubmission = null;
      selectedPrinterIds = [];
      selectedRecipientIds = [];
      allConnections = false;
      text = "";
      removeImage();
      notice = "Post submitted. Track delivery below.";
      await refreshJobs();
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
      selectedPrinterIds = selectedPrinterIds.filter(id => id !== printer.id);
      await Promise.all([refreshPrinters(), refreshConnections(), refreshJobs()]);
      notice = "Printer deleted.";
    });
  }

  function updateJob(id: string, action: "cancel" | "resolve") {
    return run(async () => {
      await api(`/jobs/${id}/${action}`, { method: "POST" });
      notice = action === "cancel" ? "Job cancelled." : "Job marked as checked.";
      await refreshJobs();
    });
  }

  onMount(() => {
    renderer = new Worker(new URL("./renderer.worker.ts", import.meta.url), { type: "module" });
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
    if (inviteToken) void loadInvitation();
    void connect();
    const timer = setInterval(() => {
      if (busy) return;
      if ((screen === "signed-in" || screen === "needs-name") && !document.hidden && Date.now() >= nextSessionRefresh) {
        void refreshAuthSession();
      }
      if (screen !== "signed-in") return;
      if (!jobsRefreshing) void refreshJobs();
      if (!printersRefreshing) { void refreshPrinters(); void refreshConnections(); }
    }, 3000);
    return () => {
      clearInterval(timer);
      renderer.terminate();
      if (previewUrl) URL.revokeObjectURL(previewUrl);
    };
  });
</script>

<svelte:head><title>Warmpost</title><meta name="referrer" content="no-referrer" /></svelte:head>

<main>
  <header>
    <div>
      <h1>Warmpost</h1>
    </div>
    {#if screen === "signed-in"}
      <div><span>{accountName}</span> <button type="button" disabled={busy} onclick={signOut}>Sign out</button></div>
    {/if}
  </header>

  {#if error}<p role="alert">{error}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}

  {#if inviteToken || inviteAccepted}
    <section class="invitation" aria-labelledby="invitation-title">
      <h2 id="invitation-title" tabindex="-1" bind:this={invitationHeading}>Invitation</h2>
      {#if inviteError}
        <p role="alert">{inviteError}</p>
        {#if inviteCanRetry}<button type="button" onclick={loadInvitation}>Retry invitation</button>{/if}
      {:else if invitation}
        <p><strong>{invitation.owner_name}</strong> invited you to send them paper posts.</p>
        {#if inviteAccepted}<p>Invitation accepted.</p>
        {:else if screen === "signed-in"}<button type="button" disabled={busy || invitationBusy} onclick={acceptInvitation}>Connect and write a post</button>
        {:else if screen === "signed-out"}<p>Sign in to accept the invitation.</p>
        {:else if screen === "needs-name"}<p>Add your name to continue to the invitation.</p>{/if}
      {:else}<p role="status">Loading invitation…</p>{/if}
    </section>
  {/if}

  {#if screen === "connecting"}
    <p role="status">Connecting…</p>
  {:else if screen === "unavailable"}
    <button type="button" onclick={finishSignIn}>Try again</button>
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
    {#if receiverSetupActive}
      <ReceiverSetup {api} {accountId} claimCode={receiverClaim} onlinked={refreshPrinters} onclaimed={claimedReceiver} onclose={() => { receiverSetupActive = false; }} />
    {:else}
    <button onclick={() => { receiverSetupActive = true; }}>Set up a printer</button>
    <div class="workspace">
      <section aria-labelledby="compose-title">
        <h2 id="compose-title" tabindex="-1" bind:this={composeHeading}>Compose a post</h2>
        <fieldset disabled={busy || pendingSubmission !== null}>
          <label for="message">Text</label>
          <textarea id="message" rows="8" bind:value={text} oninput={invalidate}></textarea>
          <label for="photo">Image (optional, up to 5 MB)</label>
          <input
            id="photo"
            type="file"
            accept="image/jpeg,image/png,image/webp"
            bind:this={imageInput}
            onchange={chooseImage}
          />
          {#if imageName}
            <button type="button" onclick={removeImage}>Remove image</button>
          {/if}
          <label for="name">From (optional)</label>
          <input
            id="name"
            maxlength="60"
            bind:value={name}
            oninput={invalidate}
            autocomplete="given-name"
          />
        </fieldset>
        <button
          type="button"
          disabled={busy || pendingSubmission !== null || (!text.trim() && !image)}
          onclick={preview}
        >
          Preview
        </button>
      </section>
      {#if previewUrl}
        <section aria-labelledby="preview-title">
          <h2 id="preview-title" tabindex="-1" bind:this={previewHeading}>Print preview</h2>
          <img class="preview" src={previewUrl} alt="Black-and-white print preview" width="384" />
          <fieldset class="audience" disabled={busy || pendingSubmission !== null}>
            <legend>Send to</legend>
            <label class="choice"><input type="checkbox" bind:checked={allConnections} onchange={changeAudience} /> All connections</label>
            <p>Send to everyone who has allowed you and has chosen a receiving printer. People without a receiving printer are left out.</p>
            {#if !allConnections}
              {#each connections as person (person.id)}
                <label class="choice"><input type="checkbox" bind:group={selectedRecipientIds} value={person.id} disabled={!person.available && !selectedRecipientIds.includes(person.id)} onchange={changeAudience} /> {person.name}{person.available ? "" : " — not ready to receive"}</label>
              {/each}
              {#each selectedRecipientIds.filter(id => !connections.some(person => person.id === id)) as id (id)}
                <label class="choice"><input type="checkbox" bind:group={selectedRecipientIds} value={id} onchange={changeAudience} /> Unavailable connection (remove from selection)</label>
              {/each}
              {#each destinations as printer (printer.id)}
                <label class="choice"><input type="checkbox" bind:group={selectedPrinterIds} value={printer.id} onchange={changeAudience} /> {printer.name} (test my printer)</label>
              {/each}
              {#each missingSelectedIds as id (id)}
                <label class="choice"><input type="checkbox" bind:group={selectedPrinterIds} value={id} onchange={changeAudience} /> Unavailable printer (remove from selection)</label>
              {/each}
            {/if}
          </fieldset>
          {#if missingRecipientIds.length}<p role="status">A selected person is not ready to receive. Remove them from this post or wait until they have a receiving printer.</p>{/if}
          {#if connectionsError}<p role="status">Connections could not be refreshed: {connectionsError}</p>{/if}
          {#if pendingSubmission}
            <p role="alert">Submission is unconfirmed. Retry to check the same submission without creating a second post.</p>
          {:else if printersLoaded && !destinations.length && !connections.length}
            <p>Accept an invitation or add a printer to start sending.</p>
          {/if}
          <p>Undelivered posts expire after seven days.</p>
          <button type="button" disabled={busy || (!hasAudience && !pendingSubmission)} onclick={send}>{pendingSubmission ? "Retry submission" : "Send post"}</button>
        </section>
      {/if}
    </div>

    <section aria-labelledby="jobs-title">
      <h2 id="jobs-title">Recent jobs</h2>
      {#if jobsError}<p role="status">{jobsError}</p>{/if}
      {#if jobs.length}
        <ul>
          {#each jobs as job (job.id)}
            <li>
              <strong>{job.recipient_name || job.printer_name}</strong> · From {job.author_name} ·
              <time datetime={new Date(job.created * 1000).toISOString()}>
                {dateFormat.format(job.created * 1000)}
              </time>
              · {jobLabels[job.state] || job.state}
              {#if job.detail}<p>{job.detail}</p>{/if}
              {#if job.can_cancel}
                <button type="button" disabled={busy} onclick={() => updateJob(job.id, "cancel")}>
                  Cancel job
                </button>
              {/if}
              {#if job.can_resolve}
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

    {#if issuedToken}
      <section aria-labelledby="printer-token-title">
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

    <section aria-labelledby="receiving-title">
      <h2 id="receiving-title">Receive posts</h2>
      <p>People send to you. Choose where new posts print. Changing this keeps your connections; posts already sent stay with their original printer.</p>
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
      <AccountSharing {api} />
    </section>


    <details class="printers">
      <summary>Printers</summary>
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
              <strong>{printer.name}</strong> · {printer.enabled ? "Enabled" : "Disabled"}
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
              <button type="button" disabled={busy} onclick={() => updatePrinter(printer.id, { enabled: !printer.enabled })}>
                {printer.enabled ? "Disable" : "Enable"}
              </button>
              <button type="button" disabled={busy || issuedToken !== null} onclick={() => rotateToken(printer)}>
                Replace receiver credential
              </button>
              <button type="button" disabled={busy} onclick={() => (managingPrinterId = managingPrinterId === printer.id ? "" : printer.id)} aria-expanded={managingPrinterId === printer.id}>Print settings</button>
              <button type="button" disabled={busy} onclick={() => deletePrinter(printer)}>Delete printer</button>
              {#if managingPrinterId === printer.id}<PrinterSettings printerId={printer.id} {api} />{/if}
            </li>
          {/each}
        </ul>
      {:else if printersLoaded}
        <p>No printers yet.</p>
      {:else if !printersError}
        <p role="status">Loading printers…</p>
      {/if}
    </details>
    {/if}
  {/if}
</main>
