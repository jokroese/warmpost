<script lang="ts">
  import { onMount, tick } from "svelte";
  export let api: (path: string, init?: RequestInit) => Promise<Response>;
  export let accountId: string;
  export let claimCode = "";
  export let testPrinter: { id: string; name: string; enabled: boolean } | null = null;
  export let onlinked: () => Promise<void>;
  export let onclaimed: () => void;
  export let onclose: () => void;
  let jobDetail = "";
  let online = false;
  let waiting = false;
  let claimStatus = "Waiting for your receiver to connect.";
  let checking = Boolean(claimCode);
  let lookupBusy = false;
  type Saved = { printer_id: string; name: string; testKey?: string; previewId?: string; jobId?: string; confirmed?: boolean };
  let saved: Saved | null = null;
  let name = "My printer";
  let busy = false;
  let error = "";
  let pollError = "";
  let notice = "";
  let jobState = "";
  let stopped = false;
  let refreshing = false;
  let heading: HTMLHeadingElement;
  const storageKey = `warmpost.receiver-onboarding.${accountId}${testPrinter ? `.test.${testPrinter.id}` : ""}`;
  const headingId = testPrinter ? `printer-test-${testPrinter.id}` : "receiver-setup-title";
  function persist() { try { if (saved) localStorage.setItem(storageKey, JSON.stringify(saved)); else localStorage.removeItem(storageKey); } catch { /* The current tab still works. */ } }
  async function run(action: () => Promise<void>) { if (busy) return; busy = true; error = ""; try { await action(); } catch (failure) { error = failure instanceof Error ? failure.message : "Please try again."; } finally { busy = false; } }
  async function refresh() {
    if (!saved || refreshing || stopped || document.hidden) return true;
    refreshing = true;
    try {
      const printers: { id: string; last_contact: number | null }[] = await (await api("/printers", { signal: AbortSignal.timeout(15_000) })).json();
      const contact = printers.find(p => p.id === saved?.printer_id)?.last_contact;
      // An idle receiver can hold an event stream for five minutes between contact updates.
      online = Boolean(contact && Date.now() / 1000 - contact < 360);
      if (saved?.jobId) {
        const jobs: { id: string; state: string; detail: string }[] = await (await api("/jobs", { signal: AbortSignal.timeout(15_000) })).json();
        const job = jobs.find(job => job.id === saved?.jobId);
        if (!stopped) { jobState = job?.state || "unknown"; jobDetail = job?.detail || ""; }
      }
      pollError = "";
      return true;
    }
    catch {
      pollError = "Could not check the test print. Check your internet connection and try again.";
      return false;
    }
    finally { refreshing = false; }
  }
  function rememberPrinter(printer: { id: string; name: string }) {
    saved = saved?.printer_id === printer.id
      ? { ...saved, name: printer.name }
      : { printer_id: printer.id, name: printer.name };
    persist();
  }
  async function checkExisting() {
    if (lookupBusy || stopped) return;
    lookupBusy = true;
    checking = true;
    error = "";
    try {
      const printer = await (await api("/receiver-pairings/lookup", { method: "POST", signal: AbortSignal.timeout(15000), body: JSON.stringify({ claim: claimCode }) })).json();
      if (printer) {
        rememberPrinter(printer);
        waiting = false;
        onclaimed();
        notice = printer.name + " is already linked to your account.";
        await refresh();
      }
      checking = false;
      if (waiting && !document.hidden) await tryClaim();
    } catch {
      error = "Could not check this receiver. Check your internet connection and try again.";
    } finally { lookupBusy = false; }
  }
  async function tryClaim() {
    if (!claimCode || busy || stopped) return;
    if (!navigator.onLine) {
      claimStatus = "Your phone is offline. Reconnect to home Wi-Fi, then return to this tab.";
      return;
    }
    claimStatus = "Checking whether your receiver has connected…";
    await run(async () => {
      let response: Response;
      try {
        response = await api("/receiver-pairings/claim", { method: "POST", signal: AbortSignal.timeout(15000), body: JSON.stringify({ name, claim: claimCode }) });
      } catch (failure) {
        if ((failure as { status?: number }).status === 404) {
          claimStatus = "Your receiver has not registered with Warmpost yet. If you have already entered Wi-Fi details, reopen the receiver setup page and check the connection or retry saved setup.";
          return;
        }
        claimStatus = "Could not check the receiver. Check your internet connection and try again.";
        throw failure;
      }
      const printer = await response.json();
      rememberPrinter(printer);
      waiting = false;
      try { sessionStorage.removeItem("warmpost.receiver-start"); } catch {}
      onclaimed(); await onlinked(); await refresh();
      await tick(); heading?.focus();
    });
  }
  async function claim(event: SubmitEvent) {
    event.preventDefault();
    waiting = true;
    try { sessionStorage.setItem("warmpost.receiver-start", JSON.stringify({ code: claimCode, name })); } catch {}
    await tryClaim();
  }
  function prepareAnotherTest() {
    if (!saved || (!saved.confirmed && !["failed", "cancelled", "expired"].includes(jobState))) return;
    saved = { printer_id: saved.printer_id, name: saved.name };
    jobState = "";
    jobDetail = "";
    persist();
  }
  async function printTest() {
    await run(async () => {
      if (!saved?.printer_id || testPrinter?.enabled === false) return;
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
      notice = "";
      await refresh();
    });
  }
  onMount(() => {
    try { const value = JSON.parse(localStorage.getItem(storageKey) || "null"); if (value && /^[a-f0-9-]{36}$/.test(value.printer_id)) saved = value; } catch {}
    if (testPrinter) rememberPrinter(testPrinter);
    try {
      const start = JSON.parse(sessionStorage.getItem("warmpost.receiver-start") || "null");
      if (claimCode && start?.code === claimCode) { name = start.name; waiting = true; }
    } catch {}
    let polling = false;
    let failures = 0;
    let nextPollAt = 0;
    async function poll() {
      if (document.hidden || stopped || polling || busy || lookupBusy || refreshing || Date.now() < nextPollAt) return;
      polling = true;
      let ok = true;
      try {
        if (claimCode && checking) {
          await checkExisting();
          ok = !error;
        } else if (claimCode && waiting) {
          await tryClaim();
          ok = navigator.onLine && !error;
        } else if (saved && !saved.confirmed) {
          ok = await refresh();
        }
      } finally {
        failures = ok ? 0 : failures + 1;
        nextPollAt = Date.now() + Math.min(60_000, 5_000 * (2 ** failures));
        polling = false;
      }
    }
    const resume = () => {
      if (document.hidden) return;
      failures = 0;
      nextPollAt = 0;
      void poll();
    };
    window.addEventListener("online", resume);
    window.addEventListener("focus", resume);
    document.addEventListener("visibilitychange", resume);
    if (claimCode || testPrinter) void tick().then(() => heading?.focus());
    void poll();
    const timer = setInterval(poll, 5_000);
    return () => {
      stopped = true; clearInterval(timer);
      window.removeEventListener("online", resume);
      window.removeEventListener("focus", resume);
      document.removeEventListener("visibilitychange", resume);
    };
  });
</script>
<section aria-labelledby={headingId} class:test-printer={testPrinter}>
  <h2 id={headingId} tabindex="-1" bind:this={heading}>{checking ? "Checking your receiver" : claimCode ? (waiting ? "Connect your receiver" : "Name your printer") : saved?.confirmed ? (testPrinter ? "Test print confirmed" : "Your printer is ready") : saved ? "Print a test" : "Set up a printer"}</h2>
  {#if error || pollError}<p role="alert">{error || pollError}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if checking}
    {#if error}<button onclick={checkExisting}>Try again</button>{:else}<p role="status">Checking whether this receiver is already linked…</p>{/if}
  {:else if claimCode}
    {#if waiting}
      <ol>
        <li>Keep this tab open and join your receiver’s Warmpost Wi-Fi network.</li>
        <li>Open <a href="http://192.168.4.1" target="_blank" rel="noreferrer">the receiver setup page</a>. Choose your home Wi-Fi and printer.</li>
        <li>After connecting, the hotspot will close. Return to this tab.</li>
      </ol>
      <p role="status">{claimStatus} This page checks automatically and will continue when the receiver connects.</p>
      <details><summary>Still waiting?</summary><p>If your phone has not reconnected, select your home Wi-Fi in Settings. If the receiver hotspot is still visible, return to its setup page to check for an error.</p></details>
      <button disabled={busy} onclick={tryClaim}>{busy ? "Checking connection…" : "Check connection"}</button>
    {:else}
    <p>Choose a name, then we’ll connect this receiver to your home Wi-Fi.</p>
    <form onsubmit={claim}><label for="setup-printer-name">Printer name</label><input id="setup-printer-name" required maxlength="60" bind:value={name} disabled={busy}><button disabled={busy || !name.trim()}>Continue to Wi-Fi setup</button></form>
    {/if}
  {:else if saved}
    {#if saved.confirmed}
      {#if testPrinter}
        <p>The sample printed on {saved.name}.</p>
        <button disabled={!testPrinter.enabled} onclick={prepareAnotherTest}>Prepare another test</button>
        <button onclick={onclose}>Close test</button>
      {:else}
        <p>{saved.name} is ready to receive posts.</p>
        <button onclick={onclose}>Start using Warmpost</button>
      {/if}
    {:else}
      {#if testPrinter}<p>Send a sample post to <strong>{saved.name}</strong>.</p>
      {:else}<p><strong>{saved.name}</strong> is linked to your account.</p>{/if}
      {#if !saved.jobId}
        <p>Switch on your printer and load paper, then send one test print.</p>
        <p role="status">{online ? "Your receiver is connected." : "Waiting for your receiver to connect. Keep it powered on."}</p>
        <button disabled={busy || testPrinter?.enabled === false} onclick={printTest}>{busy ? "Preparing test…" : "Send test print"}</button>
      {:else}
        <p role="status">
          {#if jobState === "queued"}{online ? "Your test is queued for the receiver." : "Your test is queued. Waiting for your receiver to connect."}
          {:else if jobState === "received" || jobState === "attempting"}Sending your test to the printer…
          {:else if jobState === "sent"}The test was sent. Did it print on paper?
          {:else if jobState === "uncertain"}The receiver could not confirm the result. Check the paper before sending anything again.
          {:else if ["failed", "cancelled", "expired"].includes(jobState)}The test did not complete.
          {:else}Checking your test print…{/if}
        </p>
        {#if jobDetail}<p>{jobDetail}</p>{/if}
        {#if ["failed", "cancelled", "expired"].includes(jobState)}
          <button disabled={busy || testPrinter?.enabled === false} onclick={prepareAnotherTest}>Try a new test print</button>
        {/if}
        <button disabled={busy || (Boolean(testPrinter) && !["sent", "uncertain"].includes(jobState))} onclick={() => { if (saved) { saved = { ...saved, confirmed: true }; persist(); } }}>Yes, it printed</button>
        <details><summary>Nothing printed?</summary>
          <p>Keep the receiver powered on and connected to your home Wi-Fi. Check that the printer has paper and is close to the receiver.</p>
          <p>A queued test will print when the receiver connects. Leave it queued while checking the connection.</p>
          <button disabled={refreshing} onclick={refresh}>Check connection</button>
        </details>
      {/if}
      <button disabled={busy} onclick={onclose}>{testPrinter ? "Close test" : "Finish later"}</button>
    {/if}
  {:else}
    <button onclick={onclose}>Back to Warmpost</button>
    <p>Join your receiver’s Warmpost Wi-Fi network, then open <a href="http://192.168.4.1" target="_blank" rel="noreferrer">the receiver setup page</a>.</p>
    <p>Choose your home Wi-Fi and printer. Keep the setup page open and use its Warmpost link to finish linking your receiver.</p>
    <details><summary>Already configured this receiver?</summary><p>Press and release RESET, then hold BOOT for 2 seconds during the first 5 seconds. Do not hold BOOT while pressing RESET.</p></details>
  {/if}
</section>
