<script lang="ts">
  import { onMount, tick } from "svelte";

  type Screen = "connecting" | "unavailable" | "signed-out" | "signed-in";
  type Session = { csrf_token: string };
  type Printer = {
    id: string;
    name: string;
    enabled: boolean;
    last_contact: number | null;
  };
  type PrinterToken = Printer & { token: string };
  type Job = {
    id: string;
    printer_id: string;
    printer_name: string;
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

  let screen: Screen = "connecting";
  let password = "";
  let csrfToken = "";
  let text = "";
  let name = "";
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
  let selectedPrinterId = "";
  let pendingPrinter: Printer | null = null;
  let newPrinterName = "";
  let editingPrinter: { id: string; name: string } | null = null;
  let issuedToken: PrinterToken | null = null;
  let tokenHeading: HTMLHeadingElement;
  let tokenInput: HTMLInputElement;
  let tokenStatus = "";

  $: enabledPrinters = printers.filter((printer) => printer.enabled);
  $: destination = pendingPrinter ?? enabledPrinters.find((printer) => printer.id === selectedPrinterId);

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
      endSession();
      error = "Your session ended. Sign in again to continue.";
      throw new ApiError(401, error);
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
      const response = await api("/printers");
      const latest: Printer[] = await response.json();
      if (request === printersRequest) {
        printers = latest;
        printersError = "";
        printersLoaded = true;
        if (!pendingPrinter && !latest.some((printer) => printer.id === selectedPrinterId && printer.enabled)) {
          selectedPrinterId = "";
        }
      }
    } catch {
      if (request === printersRequest) {
        printersError = "Could not refresh the printers. Warmpost will try again.";
      }
    } finally {
      if (request === printersRequest) printersRefreshing = false;
    }
  }

  async function startSession(response: Response) {
    const session: Session = await response.json();
    csrfToken = session.csrf_token;
    screen = "signed-in";
    await Promise.all([refreshJobs(), refreshPrinters()]);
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
    selectedPrinterId = "";
    pendingPrinter = null;
    newPrinterName = "";
    editingPrinter = null;
    dismissToken();
    text = "";
    name = "";
    removeImage();
    screen = "signed-out";
  }

  async function connect() {
    screen = "connecting";
    error = "";
    try {
      await startSession(await api("/session", {}, false));
    } catch (failure) {
      if (failure instanceof ApiError && failure.status === 401) {
        screen = "signed-out";
      } else {
        screen = "unavailable";
        error = errorMessage(failure);
      }
    }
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

  function signIn(event: SubmitEvent) {
    event.preventDefault();
    void run(async () => {
      const response = await api("/session", {
        method: "POST",
        body: JSON.stringify({ password }),
      }, false);
      password = "";
      await startSession(response);
    });
  }

  function signOut() {
    return run(async () => {
      await api("/session", { method: "DELETE" });
      endSession();
    });
  }

  function invalidate() {
    rendered = null;
    previewId = "";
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
    const printer = destination;
    if (!raster || !printer) return;
    return run(async () => {
      const token = csrfToken;
      if (!previewId) {
        const response = await api("/previews", {
          method: "POST",
          body: JSON.stringify({ version: 1, height: raster.height, raster: encodeRaster(raster.packed) }),
        });
        const draft: { id: string } = await response.json();
        if (token !== csrfToken) return;
        previewId = draft.id;
      }
      try {
        await api("/jobs", {
          method: "POST",
          body: JSON.stringify({ preview_id: previewId, printer_id: printer.id }),
        });
      } catch (failure) {
        if (token !== csrfToken) return;
        if (failure instanceof ApiError && failure.status < 500 && failure.status !== 408) {
          pendingPrinter = null;
          if (failure.status === 404) previewId = "";
          await refreshPrinters();
          throw failure;
        }
        pendingPrinter = printer;
        selectedPrinterId = printer.id;
        return;
      }
      if (token !== csrfToken) return;
      pendingPrinter = null;
      selectedPrinterId = "";
      text = "";
      removeImage();
      notice = `Post submitted to ${printer.name}.`;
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
    if (issuedToken || !window.confirm(`Rotate the token for ${printer.name}? The receiver will need the new token.`)) {
      return;
    }
    return run(async () => {
      await showToken(await api(`/printers/${printer.id}/rotate`, {
        method: "POST",
        body: JSON.stringify({}),
      }));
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
    void connect();
    const timer = setInterval(() => {
      if (screen !== "signed-in" || busy) return;
      if (!jobsRefreshing) void refreshJobs();
      if (!printersRefreshing) void refreshPrinters();
    }, 3000);
    return () => {
      clearInterval(timer);
      renderer.terminate();
      if (previewUrl) URL.revokeObjectURL(previewUrl);
    };
  });
</script>

<svelte:head><title>Warmpost</title></svelte:head>

<main>
  <header>
    <div>
      <h1>Warmpost</h1>
    </div>
    {#if screen === "signed-in"}
      <button type="button" disabled={busy} onclick={signOut}>Sign out</button>
    {/if}
  </header>

  {#if error}<p role="alert">{error}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}

  {#if screen === "connecting"}
    <p role="status">Connecting…</p>
  {:else if screen === "unavailable"}
    <button type="button" onclick={connect}>Try again</button>
  {:else if screen === "signed-out"}
    <form class="sign-in" onsubmit={signIn}>
      <h2>Sign in</h2>
      <label for="password">Shared password</label>
      <input
        id="password"
        type="password"
        autocomplete="current-password"
        bind:value={password}
        disabled={busy}
        required
      />
      <button type="submit" disabled={busy}>{busy ? "Signing in…" : "Sign in"}</button>
    </form>
  {:else}
    <div class="workspace">
      <section aria-labelledby="compose-title">
        <h2 id="compose-title">Compose a post</h2>
        <fieldset disabled={busy || pendingPrinter !== null}>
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
          disabled={busy || pendingPrinter !== null || (!text.trim() && !image)}
          onclick={preview}
        >
          Preview
        </button>
      </section>
      {#if previewUrl}
        <section aria-labelledby="preview-title">
          <h2 id="preview-title" tabindex="-1" bind:this={previewHeading}>Print preview</h2>
          <img class="preview" src={previewUrl} alt="Black-and-white print preview" width="384" />
          <label for="destination">Printer</label>
          <select
            id="destination"
            bind:value={selectedPrinterId}
            disabled={busy || pendingPrinter !== null || !enabledPrinters.length}
          >
            {#if pendingPrinter}
              <option value={pendingPrinter.id}>{pendingPrinter.name}</option>
            {:else}
              <option value="" disabled>Choose a printer</option>
              {#each enabledPrinters as printer (printer.id)}
                <option value={printer.id}>{printer.name}</option>
              {/each}
            {/if}
          </select>
          {#if pendingPrinter}
            <p role="alert">Warmpost could not confirm whether this post was queued.</p>
          {:else if printersLoaded && !enabledPrinters.length}
            <p>Add or enable a printer before sending.</p>
          {:else if !printersLoaded}
            <p role="status">{printersError || "Loading printers…"}</p>
          {/if}
          <button type="button" disabled={busy || !destination} onclick={send}>
            {pendingPrinter ? "Retry submission" : destination ? `Send to ${destination.name}` : "Send"}
          </button>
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
              <strong>{job.printer_name}</strong> ·
              <time datetime={new Date(job.created * 1000).toISOString()}>
                {dateFormat.format(job.created * 1000)}
              </time>
              · {jobLabels[job.state] || job.state}
              {#if job.state === "uncertain" && !job.can_resolve} · Checked{/if}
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

    <details class="printers">
      <summary>Printers</summary>
      <form onsubmit={addPrinter}>
        <label for="new-printer">Printer name</label>
        <input id="new-printer" required bind:value={newPrinterName} disabled={busy || issuedToken !== null} />
        <button type="submit" disabled={busy || issuedToken !== null || !newPrinterName.trim()}>Add printer</button>
      </form>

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
                  {:else}
                    Never
                  {/if}
                </dd>
              </dl>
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
                Rotate token
              </button>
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
</main>
