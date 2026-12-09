<script lang="ts">
  import { onMount } from 'svelte';
  type Job = { id: string; created: number; state: string; detail: string };
  let ready = false;
  let configured = false;
  let text = '';
  let name = '';
  let image: string | null = null;
  let imageName = '';
  let imageInput: HTMLInputElement;
  let previewId = '';
  let previewUrl = '';
  let busy = false;
  let error = '';
  let notice = '';
  let jobs: Job[] = [];
  const labels: Record<string, string> = {
    queued: 'Queued', attempting: 'Sending to printer', sent: 'Sent to printer',
    uncertain: 'Needs attention', failed: 'Needs attention', cancelled: 'Cancelled'
  };

  async function api(path: string, init: RequestInit = {}) {
    const response = await fetch('/api' + path, { ...init, headers: {
      'Content-Type': 'application/json', ...init.headers
    }});
    if (!response.ok) {
      const body = await response.json().catch(() => ({}));
      throw new Error(typeof body.detail === 'string' ? body.detail : 'Something went wrong. Please try again.');
    }
    return response;
  }
  async function refresh() {
    const response = await api('/jobs');
    jobs = await response.json();
  }
  async function connect() {
    error = '';
    try {
      const response = await api('/status');
      configured = (await response.json()).printer_configured;
      ready = true;
      await refresh();
    } catch (e) { error = (e as Error).message; }
  }
  function invalidate() {
    previewId = '';
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    previewUrl = '';
    notice = '';
    error = '';
  }
  async function chooseImage(event: Event) {
    invalidate();
    const file = (event.target as HTMLInputElement).files?.[0];
    image = null;
    imageName = '';
    if (!file) return;
    if (file.size > 5 * 1024 * 1024) {
      error = 'Choose a photo smaller than 5 MB.';
      imageInput.value = '';
      return;
    }
    busy = true;
    try {
      image = await new Promise<string>((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(reader.result as string);
        reader.onerror = () => reject(new Error('This photo could not be read.'));
        reader.readAsDataURL(file);
      });
      imageName = file.name;
    } catch (e) { error = (e as Error).message; }
    finally { busy = false; }
  }
  function removeImage() {
    image = null; imageName = ''; imageInput.value = ''; invalidate();
  }
  async function preview() {
    busy = true; error = ''; notice = '';
    try {
      const response = await api('/previews', { method: 'POST', body: JSON.stringify({ text, name, image }) });
      const draft = await response.json();
      const pixels = await api(`/previews/${draft.id}.png`);
      if (previewUrl) URL.revokeObjectURL(previewUrl);
      previewUrl = URL.createObjectURL(await pixels.blob());
      previewId = draft.id;
    } catch (e) { error = (e as Error).message; }
    finally { busy = false; }
  }
  async function send() {
    if (!previewId) return;
    busy = true; error = '';
    try {
      await api('/jobs', { method: 'POST', body: JSON.stringify({ preview_id: previewId }) });
      text = ''; image = null; imageName = ''; imageInput.value = '';
      invalidate();
      notice = configured ? 'Queued.' : 'Queued. Printing is not configured.';
      await refresh();
    } catch (e) { error = (e as Error).message; }
    finally { busy = false; }
  }
  async function cancel(id: string) {
    try { await api(`/jobs/${id}/cancel`, { method: 'POST' }); await refresh(); }
    catch (e) { error = (e as Error).message; }
  }
  onMount(() => {
    void connect();
    const timer = setInterval(() => { if (ready) void refresh().catch(() => {}); }, 3000);
    return () => { clearInterval(timer); if (previewUrl) URL.revokeObjectURL(previewUrl); };
  });
</script>

<svelte:head><title>Warmpost</title></svelte:head>

<main>
  <h1>Warmpost</h1>
  <p>If fax met social media.</p>
  {#if !ready}
    <p>Connecting…</p>
  {:else}
    {#if !configured}<p>Printing is not configured. Posts will stay queued.</p>{/if}
    {#if notice}<p role="status">{notice}</p>{/if}
    <div class="workspace">
      <section aria-label="Compose post">
        <fieldset disabled={busy}>
          <label for="message">Text</label>
          <textarea id="message" rows="8" bind:value={text} oninput={invalidate}></textarea>
          <label for="photo">Image (optional, up to 5 MB)</label>
          <input id="photo" type="file" accept="image/jpeg,image/png,image/webp" bind:this={imageInput} onchange={chooseImage} />
          {#if imageName}<button type="button" onclick={removeImage}>Remove image</button>{/if}
          <label for="name">From (optional)</label>
          <input id="name" maxlength="60" bind:value={name} oninput={invalidate} autocomplete="given-name" />
        </fieldset>
        <button disabled={busy || (!text.trim() && !image)} onclick={preview}>{busy ? 'Working…' : 'Preview'}</button>
      </section>
      {#if previewUrl}
        <section aria-label="Print preview">
          <h2>Preview</h2>
          <img class="preview" src={previewUrl} alt="Black-and-white print preview" width="384" />
          <button disabled={!previewId || busy} onclick={send}>Send to printer</button>
        </section>
      {/if}
    </div>
    {#if jobs.length}
      <section aria-labelledby="jobs-title">
        <h2 id="jobs-title">Recent jobs</h2>
        <ul>
          {#each jobs as job (job.id)}
            <li>
              <time datetime={new Date(job.created * 1000).toISOString()}>{new Date(job.created * 1000).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' })}</time>
              — {labels[job.state] || job.state}
              {#if job.state === 'queued'}<button onclick={() => cancel(job.id)}>Cancel</button>{/if}
              {#if job.detail}<p>{job.detail}</p>{/if}
            </li>
          {/each}
        </ul>
      </section>
    {/if}
  {/if}
  {#if error}<p role="alert">{error}</p>{/if}
</main>
