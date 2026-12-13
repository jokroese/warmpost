<script lang="ts">
  import { onMount } from "svelte";
  import QRCode from "qrcode";
  export let api: (path: string, init?: RequestInit) => Promise<Response>;
  type Invitation = { id: string; created: number; expires: number; accepted: boolean; cancelled: boolean };
  type Grant = { account_id: string; name: string; allowed: boolean };
  let invitations: Invitation[] = [];
  let grants: Grant[] = [];
  let busy = false;
  let loading = true;
  let error = "";
  let notice = "";
  let inviteUrl = "";
  let qr = "";
  let copied = false;
  const date = (value: number) => new Date(value * 1000).toLocaleString("en-GB");
  async function load() {
    const [invites, senders] = await Promise.all([api("/invitations"), api("/senders")]);
    invitations = await invites.json();
    grants = await senders.json();
  }
  async function run(action: () => Promise<void>) {
    if (busy) return;
    busy = true; error = ""; notice = "";
    try { await action(); } catch (failure) { error = failure instanceof Error ? failure.message : "Please try again."; }
    finally { busy = false; }
  }
  function createInvite() {
    return run(async () => {
      const response = await api("/invitations", { method: "POST", body: "{}" });
      const result: { token: string; invitation: Invitation } = await response.json();
      invitations = [result.invitation, ...invitations];
      const url = new URL("/", window.location.origin);
      url.searchParams.set("invite", result.token);
      inviteUrl = url.toString();
      copied = false;
      qr = await QRCode.toDataURL(inviteUrl, { width: 240, margin: 4, errorCorrectionLevel: "M" });
    });
  }
  function cancelInvite(invitation: Invitation) {
    return run(async () => {
      await api(`/invitations/${encodeURIComponent(invitation.id)}/cancel`, { method: "POST" });
      invitations = invitations.map(item => item.id === invitation.id ? { ...item, cancelled: true } : item);
      inviteUrl = ""; qr = "";
      notice = "Invitation cancelled.";
    });
  }
  function setAllowed(grant: Grant) {
    return run(async () => {
      await api(`/senders/${encodeURIComponent(grant.account_id)}`, { method: "PATCH", body: JSON.stringify({ allowed: !grant.allowed }) });
      grants = grants.map(item => item.account_id === grant.account_id ? { ...item, allowed: !item.allowed } : item);
      notice = grant.allowed ? "Connection disabled. Future posts from this person are blocked." : "Connection enabled.";
    });
  }
  onMount(() => { void run(load).finally(() => { loading = false; }); });
</script>

<div class="sharing">
  {#if error}<p role="alert">{error}</p>{/if}
  {#if notice}<p role="status">{notice}</p>{/if}
  {#if loading}<p role="status">Loading sharing controls…</p>
  {:else}
    {#if error}<button type="button" disabled={busy} onclick={() => run(load)}>Try again</button>{/if}
    <h3>Invite someone to send to me</h3>
    <p>Share an invitation to let someone send you paper posts. Each link can be accepted once and expires after seven days.</p>
    <button type="button" disabled={busy} onclick={createInvite}>Create invitation</button>
    {#if inviteUrl}
      <label for={"account-invitation"}>Invitation link</label>
      <input id={"account-invitation"} value={inviteUrl} readonly onclick={(event) => event.currentTarget.select()} />
      <button type="button" onclick={() => run(async () => { await navigator.clipboard.writeText(inviteUrl); copied = true; })}>{copied ? "Copied" : "Copy link"}</button>
      {#if qr}<img class="invite-qr" src={qr} alt="QR code for this invitation" width="240" height="240" />{/if}
      <p>The link is shown only now. Share it privately.</p>
    {/if}
    {#if invitations.length}
      <ul class="compact-list">
        {#each invitations as invitation (invitation.id)}
          <li>
            Created {date(invitation.created)} ·
            {#if invitation.cancelled}Cancelled
            {:else if invitation.accepted}Accepted
            {:else if invitation.expires * 1000 < Date.now()}Expired
            {:else}Expires {date(invitation.expires)} <button type="button" disabled={busy} onclick={() => cancelInvite(invitation)}>Cancel invitation</button>{/if}
          </li>
        {/each}
      </ul>
    {/if}
    <h3>Who can send to me</h3>
    {#if !grants.length}<p>Nobody has connected yet.</p>{/if}
    <ul class="compact-list">
      {#each grants as grant (grant.account_id)}
        <li><strong>{grant.name}</strong> · {grant.allowed ? "Allowed" : "Blocked"} <button type="button" disabled={busy} onclick={() => setAllowed(grant)}>{grant.allowed ? "Block sender" : "Allow sender"}</button></li>
      {/each}
    </ul>
  {/if}
</div>
