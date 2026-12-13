<script lang="ts">
  import { onMount } from "svelte";

  export let printerId: string;
  export let api: (path: string, init?: RequestInit) => Promise<Response>;
  type Window = { weekday: number; start_minute: number; end_minute: number };
  type Settings = { timezone: string; windows: Window[]; paused: boolean; per_sender_limit: number | null; total_limit: number | null };
  type Hours = { weekday: number; start: string; end: string };
  const days = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
  let settings: Settings | null = null;
  let hours: Hours[] = [];
  let senderLimit = "";
  let totalLimit = "";
  let busy = false;
  let loading = true;
  let error = "";
  let notice = "";
  const guessedTimezone = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const time = (minute: number) => `${String(Math.floor(minute / 60)).padStart(2, "0")}:${String(minute % 60).padStart(2, "0")}`;
  const minutes = (value: string) => { const [h, m] = value.split(":").map(Number); return h * 60 + m; };
  const base = () => `/printers/${encodeURIComponent(printerId)}`;

  async function load() {
    const settingsResponse = await api(`${base()}/settings`);
    settings = await settingsResponse.json();
    hours = settings!.windows.map(window => ({ weekday: window.weekday, start: time(window.start_minute), end: window.end_minute === 1440 ? "24:00" : time(window.end_minute) }));
    senderLimit = settings!.per_sender_limit === null ? "" : String(settings!.per_sender_limit);
    totalLimit = settings!.total_limit === null ? "" : String(settings!.total_limit);
  }
  async function run(action: () => Promise<void>) {
    if (busy) return;
    busy = true; error = ""; notice = "";
    try { await action(); } catch (failure) { error = failure instanceof Error ? failure.message : "Please try again."; }
    finally { busy = false; }
  }
  function saveSettings(event: SubmitEvent) {
    event.preventDefault();
    return run(async () => {
      if (!settings) return;
      const windows: Window[] = [];
      for (const row of hours) {
        const start = minutes(row.start), end = minutes(row.end);
        if (!Number.isFinite(start) || !Number.isFinite(end) || start < 0 || start >= 1440 || end < 0 || end > 1440 || start === end) throw new Error("Choose different start and end times for each window.");
        if (end > start) windows.push({ weekday: row.weekday, start_minute: start, end_minute: end });
        else {
          windows.push({ weekday: row.weekday, start_minute: start, end_minute: 1440 });
          if (end > 0) windows.push({ weekday: (row.weekday + 1) % 7, start_minute: 0, end_minute: end });
        }
      }
      const response = await api(`${base()}/settings`, { method: "PUT", body: JSON.stringify({ ...settings, timezone: settings.timezone.trim(), windows, per_sender_limit: senderLimit === "" ? null : Number(senderLimit), total_limit: totalLimit === "" ? null : Number(totalLimit) }) });
      settings = await response.json();
      notice = "Print settings saved.";
    });
  }
  onMount(() => { void run(load).finally(() => { loading = false; }); });
</script>

<div class="sharing">
  {#if error}<p role="alert">{error}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if loading}<p role="status">Loading printer controls…</p>
  {:else if !settings}<button type="button" disabled={busy} onclick={() => run(load)}>Try again</button>
  {:else}
    <h3>When to print</h3>
    <form onsubmit={saveSettings}>
      <fieldset disabled={busy}>
        <label class="choice"><input type="checkbox" bind:checked={settings.paused} /> Pause printing</label>
        <p>Queued posts wait while paused or outside allowed hours. Undelivered posts expire after seven days.</p>
        <label for={`timezone-${printerId}`}>Time zone</label>
        <input id={`timezone-${printerId}`} required bind:value={settings.timezone} placeholder="Europe/Amsterdam" />
        {#if guessedTimezone !== settings.timezone}<button type="button" onclick={() => { if (settings) settings.timezone = guessedTimezone; }}>Use my time zone ({guessedTimezone})</button>{/if}
        <p>With no weekly windows, printing is allowed at any time. An end time earlier than the start continues into the next day.</p>
        {#each hours as row, index}
          <div class="hours-row">
            <label>Day<select bind:value={row.weekday}>{#each days as day, weekday}<option value={weekday}>{day}</option>{/each}</select></label>
            <label>From<input type="time" required bind:value={row.start} /></label>
            <label>Until<input type="text" required pattern="([01][0-9]|2[0-3]):[0-5][0-9]|24:00" placeholder="18:00" bind:value={row.end} aria-label={`End time for window ${index + 1}; use 24:00 for midnight`} /></label>
            <button type="button" onclick={() => { hours = hours.filter((_, i) => i !== index); }}>Remove window</button>
          </div>
        {/each}
        <button type="button" onclick={() => { hours = [...hours, { weekday: 0, start: "09:00", end: "18:00" }]; }}>Add weekly window</button>
        <label for={`sender-limit-${printerId}`}>Limit per sender over 24 hours (optional)</label>
        <input id={`sender-limit-${printerId}`} type="text" inputmode="numeric" pattern="[1-9][0-9]*" bind:value={senderLimit} />
        <label for={`total-limit-${printerId}`}>Printer limit over 24 hours (optional)</label>
        <input id={`total-limit-${printerId}`} type="text" inputmode="numeric" pattern="[1-9][0-9]*" bind:value={totalLimit} />
        <p>Leave a limit blank for no limit. Limits count posts over the previous 24 hours.</p>
        <button type="submit">Save print settings</button>
      </fieldset>
    </form>
  {/if}
</div>
