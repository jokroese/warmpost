<script lang="ts">
  import { createAuthClient } from "better-auth/svelte";
  import { emailOTPClient } from "better-auth/client/plugins";
  import { onMount, tick } from "svelte";

  type Step = "loading" | "email" | "code" | "name" | "signed-in";
  type User = { id: string; email: string; name: string };
  type Invitation = { printerName: string; ownerName: string; accepted: boolean };
  type Connection = { id: string; name: string; owner: string };
  type TestMessage = { email: string; code: string; sentAt: number };
  type PendingCode = { email: string; resendAvailableAt: number };

  const authClient = createAuthClient({ plugins: [emailOTPClient()] });
  const pendingCodeKey = "warmpost-better-auth-pending-code";
  const resendDelay = 30_000;
  const inboxPage = location.pathname === "/inbox";
  const pageUrl = new URL(location.href);
  let inviteToken = pageUrl.searchParams.get("invite");
  let step: Step = "loading";
  let user: User | null = null;
  let email = "";
  let code = "";
  let name = "";
  let busy = false;
  let error = "";
  let notice = "";
  let emailField: HTMLInputElement;
  let codeField: HTMLInputElement;
  let nameField: HTMLInputElement;
  let invitationHeading: HTMLHeadingElement;
  let workspaceHeading: HTMLHeadingElement;
  let pendingCode: PendingCode | null = null;
  let now = Date.now();

  let invitation: Invitation | null = null;
  let invitationError = "";
  let invitationCanRetry = false;
  let invitationLoading = false;
  let connections: Connection[] = [];
  let prototypeError = "";
  let prototypeLoading = false;
  let invitationCreateError = "";
  let invitationCreating = false;

  let inboxLoading = false;
  let inboxError = "";
  let messages: TestMessage[] = [];

  $: resendIn = pendingCode
    ? Math.max(0, Math.ceil((pendingCode.resendAvailableAt - now) / 1_000))
    : 0;
  $: emailWait = pendingCode?.email === email.trim().toLowerCase() ? resendIn : 0;

  onMount(() => {
    if (inboxPage) {
      void loadInbox();
      return;
    }

    try {
      const saved = JSON.parse(sessionStorage.getItem(pendingCodeKey) ?? "null");
      if (typeof saved?.email === "string" && Number.isFinite(saved.resendAvailableAt)) {
        pendingCode = saved;
      }
    } catch { /* The code can still be entered without browser storage. */ }

    void restoreSession();
    void loadInvitation();
    const clock = window.setInterval(() => { now = Date.now(); }, 1_000);
    return () => { window.clearInterval(clock); };
  });

  function storePendingCode() {
    try {
      if (pendingCode && step === "code") {
        sessionStorage.setItem(pendingCodeKey, JSON.stringify(pendingCode));
      } else {
        sessionStorage.removeItem(pendingCodeKey);
      }
    } catch { /* Browser storage is only needed to restore an in-progress sign-in. */ }
  }

  async function focusStep() {
    await tick();
    if (step === "email") emailField?.focus();
    if (step === "code") codeField?.focus();
    if (step === "name") nameField?.focus();
    if (step === "signed-in") {
      if (inviteToken && !invitationError && !invitation?.accepted) invitationHeading?.focus();
      else workspaceHeading?.focus();
    }
  }

  function showUser(currentUser: User) {
    user = currentUser;
    name = currentUser.name;
    step = name.trim() ? "signed-in" : "name";
    code = "";
    pendingCode = null;
    storePendingCode();
  }

  function showExpiredSession(message: string) {
    email = user?.email ?? "";
    user = null;
    connections = [];
    notice = "";
    step = "email";
    error = message;
    void focusStep();
  }

  async function loadPrototype() {
    const currentUser = user;
    prototypeLoading = true;
    prototypeError = "";
    try {
      const response = await fetch("/api/prototype");
      if (response.status === 401 && user === currentUser) {
        showExpiredSession("Your session expired. Sign in again to continue.");
        return;
      }
      if (!response.ok) throw new Error();
      const data: { user: User | null; connections: Connection[] } = await response.json();
      if (user !== currentUser) return;
      if (data.user) connections = data.connections;
      else showExpiredSession("Your session expired. Sign in again to continue.");
    } catch {
      if (user === currentUser) prototypeError = "Couldn’t load your printers. Try again.";
    } finally {
      if (user === currentUser || !user) prototypeLoading = false;
    }
  }

  async function restoreSession() {
    busy = true;
    error = "";
    try {
      const { data, error: sessionError } = await authClient.getSession();
      if (sessionError) throw new Error();
      if (data?.user) {
        showUser(data.user);
        if (step === "signed-in") void loadPrototype();
      } else {
        email = pendingCode?.email ?? "";
        step = pendingCode ? "code" : "email";
      }
    } catch {
      error = "Couldn’t check whether you’re signed in. Try again.";
    } finally {
      busy = false;
      void focusStep();
    }
  }

  function retryDelay(response: Response) {
    const header = response.headers.get("Retry-After") ?? response.headers.get("X-Retry-After");
    if (!header) return resendDelay;
    const seconds = Number(header);
    const delay = Number.isFinite(seconds) ? seconds * 1_000 : Date.parse(header) - Date.now();
    return Number.isFinite(delay) ? Math.max(resendDelay, delay) : resendDelay;
  }

  async function sendCode(resending: boolean) {
    if (busy) return;

    const address = resending ? pendingCode?.email : email.trim().toLowerCase();
    if (!address || (pendingCode?.email === address && pendingCode.resendAvailableAt > Date.now())) return;

    busy = true;
    error = "";
    notice = "";
    let cooldown = resendDelay;
    try {
      const { error: sendError } = await authClient.emailOtp.sendVerificationOtp({
        email: address,
        type: "sign-in",
        fetchOptions: {
          onError: ({ response }) => {
            if (response.status === 429) cooldown = retryDelay(response);
          },
        },
      });

      now = Date.now();
      if (!sendError || sendError.status === 429) {
        pendingCode = { email: address, resendAvailableAt: now + cooldown };
      }

      if (sendError?.status === 429) {
        storePendingCode();
        error = "Too many requests. Wait before requesting another code.";
      } else if (sendError) {
        error = "Couldn’t send a code. Try again.";
      } else {
        email = address;
        code = "";
        step = "code";
        storePendingCode();
        if (resending) notice = "A new code was sent.";
      }
    } catch {
      error = "Couldn’t send a code. Try again.";
    } finally {
      busy = false;
      if (!error) void focusStep();
    }
  }

  function changeEmail() {
    step = "email";
    code = "";
    error = "";
    notice = "";
    storePendingCode();
    void focusStep();
  }

  async function verifyCode(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !pendingCode) return;

    error = "";
    notice = "";
    const otp = code.replace(/\s/g, "");
    if (!/^\d{6}$/.test(otp)) {
      error = "Enter the 6-digit code.";
      void focusStep();
      return;
    }

    busy = true;
    try {
      const { data, error: verificationError } = await authClient.signIn.emailOtp({
        email: pendingCode.email,
        otp,
      });

      if (verificationError?.code === "TOO_MANY_ATTEMPTS") {
        error = "Too many incorrect codes. Request a new code.";
      } else if (verificationError?.status === 429) {
        error = "Too many attempts. Wait a moment, then try again.";
      } else if (verificationError?.code === "OTP_EXPIRED") {
        error = "That code has expired. Request a new code.";
      } else if (verificationError?.code === "INVALID_OTP") {
        error = "That code is incorrect. Check the latest code and try again.";
      } else if (data?.user) {
        showUser(data.user);
        if (step === "signed-in") void loadPrototype();
      } else {
        error = "Couldn’t verify the code. Try again.";
      }
    } catch {
      error = "Couldn’t verify the code. Try again.";
    } finally {
      busy = false;
      void focusStep();
    }
  }

  async function saveName(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !user) return;

    error = "";
    const displayName = name.trim();
    if (!displayName) {
      error = "Enter your name.";
      void focusStep();
      return;
    }

    busy = true;
    try {
      const { error: updateError } = await authClient.updateUser({ name: displayName });
      if (updateError?.status === 401) {
        showExpiredSession("Your session expired. Sign in again to finish setting up your account.");
      } else {
        if (updateError) throw new Error();
        showUser({ ...user, name: displayName });
        void loadPrototype();
      }
    } catch {
      error = "Couldn’t save your name. Try again.";
    } finally {
      busy = false;
      void focusStep();
    }
  }

  async function signOut() {
    busy = true;
    error = "";
    try {
      const { error: signOutError } = await authClient.signOut();
      if (signOutError) throw new Error();
      user = null;
      pendingCode = null;
      email = "";
      name = "";
      connections = [];
      notice = "";
      step = "email";
      storePendingCode();
    } catch {
      error = "Couldn’t sign out. Try again.";
    } finally {
      busy = false;
      void focusStep();
    }
  }

  async function loadInvitation() {
    if (inviteToken === null) return;
    if (!inviteToken) {
      invitationError = "This invitation is invalid.";
      return;
    }

    invitationLoading = true;
    invitationError = "";
    invitationCanRetry = false;
    try {
      const response = await fetch(`/api/invitations/${encodeURIComponent(inviteToken)}`);
      if (response.status === 404 || response.status === 410) await showUnavailableInvitation(response);
      else {
        if (!response.ok) throw new Error();
        invitation = await response.json();
      }
    } catch {
      invitationError = "Couldn’t load the invitation. Try again.";
      invitationCanRetry = true;
    } finally {
      invitationLoading = false;
    }
  }

  async function showUnavailableInvitation(response: Response) {
    invitation = null;
    const data: { error?: string } = await response.json().catch(() => ({}));
    invitationError = response.status === 404
      ? "This invitation is invalid."
      : data.error ?? "This invitation is unavailable.";
  }

  async function acceptInvitation() {
    if (!inviteToken || busy) return;

    busy = true;
    invitationError = "";
    try {
      const response = await fetch(`/api/invitations/${encodeURIComponent(inviteToken)}`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}",
      });
      if (response.status === 401) {
        showExpiredSession("Sign in again to accept the invitation.");
      } else if (response.status === 404 || response.status === 409 || response.status === 410) {
        await showUnavailableInvitation(response);
      } else {
        if (!response.ok) throw new Error();
        inviteToken = null;
        invitation = null;
        pageUrl.searchParams.delete("invite");
        history.replaceState(history.state, "", pageUrl);
        notice = "Invitation accepted.";
        void loadPrototype();
        void focusStep();
      }
    } catch {
      invitationError = "Couldn’t accept the invitation. Try again.";
    } finally {
      busy = false;
    }
  }

  async function tryInvitation() {
    invitationCreateError = "";
    invitationCreating = true;
    try {
      const response = await fetch("/api/prototype/invitations", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}",
      });
      if (!response.ok) throw new Error();
      const data: { inviteUrl: string } = await response.json();
      location.assign(data.inviteUrl);
    } catch {
      invitationCreateError = "Couldn’t create a test invitation. Try again.";
      invitationCreating = false;
    }
  }

  async function loadInbox() {
    inboxLoading = true;
    inboxError = "";
    try {
      const response = await fetch("/api/inbox");
      if (response.status === 404) {
        inboxError = "The test inbox is unavailable.";
      } else {
        if (!response.ok) throw new Error();
        const data: { messages: TestMessage[] } = await response.json();
        messages = [...data.messages].sort((a, b) => b.sentAt - a.sentAt);
      }
    } catch {
      inboxError = "Couldn’t load the test inbox. Try refreshing.";
    } finally {
      inboxLoading = false;
    }
  }
</script>

<svelte:head>
  <title>{inboxPage ? "Test inbox · Warmpost prototype" : "Warmpost · Sign-in prototype"}</title>
</svelte:head>

<main>
  {#if inboxPage}
    <h1>Test inbox</h1>
    <p>Copy your code, then return to the Warmpost tab where you requested it.</p>
    <p>This is a local test inbox. No emails are sent.</p>
    <div>
      <button type="button" disabled={inboxLoading} onclick={loadInbox}>Refresh inbox</button>
    </div>

    {#if inboxError}
      <p role="alert">{inboxError}</p>
    {:else if inboxLoading && messages.length === 0}
      <p role="status">Loading test inbox…</p>
    {:else if messages.length === 0}
      <p role="status">No codes yet.</p>
    {:else}
      <ul class="compact-list" aria-label="Test messages">
        {#each messages as message}
          {@const sent = new Date(message.sentAt)}
          <li>
            <p><strong>{message.email}</strong></p>
            <p>Code <code>{message.code}</code></p>
            <p><time datetime={sent.toISOString()}>{sent.toLocaleString("en-GB")}</time></p>
          </li>
        {/each}
      </ul>
    {/if}
  {:else}
    <header>
      <h1>Warmpost</h1>
      {#if user}
        <button type="button" onclick={signOut} disabled={busy || invitationCreating}>Sign out</button>
      {/if}
    </header>

    {#if inviteToken !== null}
      <section class="invitation" aria-labelledby="invitation-title">
        <h2 id="invitation-title" tabindex="-1" bind:this={invitationHeading}>Printer invitation</h2>
        {#if invitationLoading}
          <p role="status">Loading invitation…</p>
        {:else if invitation?.accepted}
          <p>This invitation has already been used.</p>
        {:else if invitation}
          <p><strong>{invitation.ownerName}</strong> invited you to send posts to <strong>{invitation.printerName}</strong>.</p>
          {#if step === "signed-in"}
            <button type="button" onclick={acceptInvitation} disabled={busy || prototypeLoading || invitationCreating}>Accept invitation</button>
          {:else if step === "email" || step === "code"}
            <p>Sign in to accept the invitation.</p>
          {/if}
        {/if}
        {#if invitationError}
          <p role="alert">{invitationError}</p>
          {#if invitationCanRetry}
            <button type="button" onclick={loadInvitation}>Retry invitation</button>
          {/if}
        {/if}
      </section>
    {/if}

    {#if error}
      <p role="alert">{error}</p>
    {/if}
    {#if notice}
      <p role="status">{notice}</p>
    {/if}

    {#if step === "loading"}
      {#if error}
        <button type="button" onclick={restoreSession} disabled={busy}>Retry sign-in check</button>
      {:else}
        <p role="status">Checking your sign-in…</p>
      {/if}
    {:else if step === "email"}
      <form class="sign-in" aria-labelledby="email-title" onsubmit={(event) => { event.preventDefault(); void sendCode(false); }}>
        <h2 id="email-title">Continue with email</h2>
        <p>We’ll send you a code to sign in or create an account.</p>
        <label for="email">Email address</label>
        <input id="email" type="email" autocomplete="email" required bind:this={emailField} bind:value={email} disabled={busy || invitationCreating} />
        <button type="submit" disabled={busy || invitationCreating || emailWait > 0}>
          {busy ? "Sending…" : emailWait > 0 ? `Send code in ${emailWait}s` : "Send code"}
        </button>
      </form>
    {:else if step === "code"}
      <form class="sign-in" aria-labelledby="code-title" onsubmit={verifyCode}>
        <h2 id="code-title">Enter your code</h2>
        <p>Enter the code for <strong>{pendingCode?.email}</strong>.</p>
        <p>For this prototype, find it in the <a href="/inbox" target="_blank" rel="noopener noreferrer">test inbox (new tab)</a>. No email was sent.</p>
        <label for="code">6-digit code</label>
        <input id="code" type="text" inputmode="numeric" autocomplete="one-time-code" maxlength="24" required bind:this={codeField} bind:value={code} disabled={busy || invitationCreating} />
        <button type="submit" disabled={busy || invitationCreating}>Continue</button>
        <div>
          <button type="button" onclick={() => sendCode(true)} disabled={busy || invitationCreating || resendIn > 0}>
            {resendIn > 0 ? `Resend in ${resendIn}s` : "Resend code"}
          </button>
          <button type="button" onclick={changeEmail} disabled={busy || invitationCreating}>Use a different email</button>
        </div>
      </form>
    {:else if step === "name"}
      <form class="sign-in" aria-labelledby="name-title" onsubmit={saveName}>
        <h2 id="name-title">Add your name</h2>
        <p>Printer owners will see this name when you send them a post.</p>
        <label for="name">Name</label>
        <input id="name" autocomplete="name" required bind:this={nameField} bind:value={name} disabled={busy || invitationCreating} />
        <button type="submit" disabled={busy || invitationCreating}>Save and continue</button>
      </form>
    {:else}
      <section aria-labelledby="printers-title">
        <h2 id="printers-title" tabindex="-1" bind:this={workspaceHeading}>Your printers</h2>
        <p>Signed in as <strong>{user?.name}</strong> ({user?.email}).</p>
        {#if prototypeLoading}
          <p role="status">Loading printers…</p>
        {:else if prototypeError}
          <p role="alert">{prototypeError}</p>
          <button type="button" onclick={loadPrototype} disabled={busy || invitationCreating}>Retry printers</button>
        {:else if connections.length}
          <ul class="compact-list">
            {#each connections as connection (connection.id)}
              <li><strong>{connection.name}</strong> (shared by {connection.owner})</li>
            {/each}
          </ul>
        {:else}
          <p>No connected printers yet.</p>
        {/if}
      </section>
    {/if}

    <footer>
      <p>Prototype · no real printers</p>
      <div class="prototype-controls">
        <a href="/inbox" target="_blank" rel="noopener noreferrer">Open test inbox (new tab)</a>
        <button type="button" onclick={tryInvitation} disabled={busy || invitationCreating}>
          {invitationCreating ? "Creating invitation…" : "Try a new printer invitation"}
        </button>
      </div>
      {#if invitationCreateError}
        <p role="alert">{invitationCreateError}</p>
      {/if}
    </footer>
  {/if}
</main>
