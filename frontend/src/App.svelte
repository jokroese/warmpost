<script lang="ts">
  import { onMount, tick } from "svelte";

  type Screen = "connecting" | "unavailable" | "signed-out" | "signed-in";
  type Session = { csrf_token: string };
  type Job = {
    id: string;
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
  const jobDate = new Intl.DateTimeFormat("en-GB", {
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

  async function startSession(response: Response) {
    const session: Session = await response.json();
    csrfToken = session.csrf_token;
    screen = "signed-in";
    await refreshJobs();
  }

  function endSession() {
    csrfToken = "";
    jobsRequest++;
    jobs = [];
    jobsLoaded = false;
    jobsRefreshing = false;
    jobsError = "";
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
    if (!raster) return;
    return run(async () => {
      if (!previewId) {
        const response = await api("/previews", {
          method: "POST",
          body: JSON.stringify({ version: 1, height: raster.height, raster: encodeRaster(raster.packed) }),
        });
        const draft: { id: string } = await response.json();
        previewId = draft.id;
      }
      await api("/jobs", { method: "POST", body: JSON.stringify({ preview_id: previewId }) });
      text = "";
      removeImage();
      notice = "Queued for printing.";
      await refreshJobs();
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
      if (screen === "signed-in" && !busy && !jobsRefreshing) void refreshJobs();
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
        <fieldset disabled={busy}>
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
        <button type="button" disabled={busy || (!text.trim() && !image)} onclick={preview}>
          Preview
        </button>
      </section>
      {#if previewUrl}
        <section aria-labelledby="preview-title">
          <h2 id="preview-title" tabindex="-1" bind:this={previewHeading}>Print preview</h2>
          <img class="preview" src={previewUrl} alt="Black-and-white print preview" width="384" />
          <button type="button" disabled={busy} onclick={send}>Queue for printing</button>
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
              <time datetime={new Date(job.created * 1000).toISOString()}>
                {jobDate.format(job.created * 1000)}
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
  {/if}
</main>
