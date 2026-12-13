<script lang="ts">
  import { onMount, tick } from "svelte";
  export let api: (path: string, init?: RequestInit) => Promise<Response>;
  export let accountId: string;
  export let claimCode = "";
  export let onlinked: () => Promise<void>;
  export let onclaimed: () => void;
  type Saved = { printer_id: string; name: string; testKey?: string; previewId?: string; jobId?: string; confirmed?: boolean };
  let saved: Saved | null = null;
  let name = "My printer";
  let busy = false;
  let error = "";
  let notice = "";
  let jobState = "";
  let stopped = false;
  let refreshing = false;
  let heading: HTMLHeadingElement;
  const storageKey = `warmpost.receiver-onboarding.${accountId}`;
  function persist() { try { if (saved) localStorage.setItem(storageKey, JSON.stringify(saved)); else localStorage.removeItem(storageKey); } catch { /* The current tab still works. */ } }
  async function run(action: () => Promise<void>) { if (busy) return; busy = true; error = ""; try { await action(); } catch (failure) { error = failure instanceof Error ? failure.message : "Please try again."; } finally { busy = false; } }
  async function refresh() {
    if (!saved?.jobId || refreshing || stopped) return;
    refreshing = true;
    try { const jobs: { id: string; state: string }[] = await (await api("/jobs")).json(); if (!stopped) jobState = jobs.find(job => job.id === saved?.jobId)?.state || "unknown"; }
    catch { error = "Could not check the test print. Check your internet connection and try again."; }
    finally { refreshing = false; }
  }
  async function claim(event: SubmitEvent) {
    event.preventDefault();
    await run(async () => {
      const printer = await (await api("/receiver-pairings/claim", { method: "POST", body: JSON.stringify({ name, claim: claimCode }) })).json();
      saved = { printer_id: printer.id, name: printer.name }; persist();
      onclaimed(); await onlinked();
      notice = "Your receiver is linked. Now check that it prints.";
    });
  }
  function reset() { saved = null; persist(); error = ""; notice = ""; jobState = ""; }
  async function printTest() {
    await run(async () => {
      if (!saved?.printer_id) return;
      if (!saved.previewId) {
        const worker = new Worker(new URL("./renderer.worker.ts", import.meta.url), { type: "module" });
        try {
          const raster = await new Promise<{ height: number; packed: Uint8Array }>((resolve, reject) => {
            worker.onmessage = e => e.data.error ? reject(new Error(e.data.error)) : resolve(e.data);
            worker.onerror = () => reject(new Error("Could not prepare the test print. Please try again."));
            worker.postMessage({ text: "Hello from Warmpost!\n\nYour receiver is connected. If you can read this on paper, confirm it in Warmpost.", name: "Warmpost", image: null });
          });
          let binary = "";
          for (let i = 0; i < raster.packed.length; i += 8192) binary += String.fromCharCode(...raster.packed.subarray(i, i + 8192));
          const preview = await (await api("/previews", { method: "POST", body: JSON.stringify({ version: 1, height: raster.height, raster: btoa(binary) }) })).json();
          saved = { ...saved, previewId: preview.id, testKey: crypto.randomUUID() }; persist();
        } finally { worker.terminate(); }
      }
      const result = await (await api("/jobs", { method: "POST", body: JSON.stringify({ preview_id: saved.previewId, printer_ids: [saved.printer_id], recipient_ids: [], all: false, idempotency_key: saved.testKey }) })).json();
      saved = { ...saved, jobId: result.deliveries[0].id }; persist();
      notice = "Test post queued. Wait for the paper before confirming.";
      await refresh();
    });
  }
  onMount(() => {
    try { const value = JSON.parse(localStorage.getItem(storageKey) || "null"); if (value && /^[a-f0-9-]{36}$/.test(value.printer_id)) saved = value; } catch {}
    if (claimCode) void tick().then(() => heading?.focus());
    void refresh(); const timer = setInterval(() => { if (!busy && !saved?.confirmed) void refresh(); }, 5000);
    return () => { stopped = true; clearInterval(timer); };
  });
</script>
<section aria-labelledby="receiver-setup-title">
  <h2 id="receiver-setup-title" tabindex="-1" bind:this={heading}>{claimCode ? "Finish setting up your printer" : "Set up a printer"}</h2>
  {#if error}<p role="alert">{error}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if claimCode}
    <p>Your receiver has connected to Wi-Fi. Give this printer a name and link it to your account.</p>
    <form onsubmit={claim}><label for="setup-printer-name">Printer name</label><input id="setup-printer-name" required maxlength="60" bind:value={name} disabled={busy}><button disabled={busy || !name.trim()}>Link to my account</button></form>
  {:else if saved}
    <h3>{saved.name} is linked</h3>
    {#if saved.confirmed}<p role="status">Test print confirmed. Your printer is ready.</p><button onclick={reset}>Close setup</button>
    {:else}
      <p>Keep the printer switched on with paper loaded.</p>
      {#if !saved.jobId}<button disabled={busy} onclick={printTest}>Send test print</button>
      {:else}<p role="status">Test post: {jobState === "sent" ? "sent to printer — please check the paper" : jobState || "queued"}.</p><p>If no paper appears, check the printer’s power, paper and distance from the receiver. You can inspect the post in Recent jobs below.</p><button disabled={busy} onclick={() => { if (saved) { saved = { ...saved, confirmed: true }; persist(); } }}>Yes, it printed</button>{/if}
      <button disabled={busy} onclick={reset}>Finish later</button>
    {/if}
  {:else}
    <ol>
      <li>Turn on your printer and receiver.</li>
      <li>Scan the receiver’s Wi-Fi QR code, or join its <strong>Warmpost-…</strong> network in your phone’s Wi-Fi settings.</li>
      <li>Open <a href="http://192.168.4.1" target="_blank" rel="noreferrer">http://192.168.4.1</a> and choose your home Wi-Fi and printer.</li>
      <li>The receiver page will guide you back here to finish.</li>
    </ol>
    <details><summary>Already configured this receiver?</summary><p>Press and release RESET, then hold BOOT for 2 seconds during the first 5 seconds. Do not hold BOOT while pressing RESET.</p></details>
  {/if}
</section>
