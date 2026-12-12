<script module lang="ts">
  import { emailOTPClient } from "better-auth/client/plugins";
  import { createAuthClient } from "better-auth/svelte";

  export const authClient = createAuthClient({ plugins: [emailOTPClient()] });
  export const pendingCodeKey = "warmpost-better-auth-pending-code";
</script>

<script lang="ts">
  import { onMount, tick } from "svelte";

  export let needsName: boolean;
  export let signingOut: boolean;
  export let onAuthenticated: () => void;
  export let onSessionExpired: () => void;
  export let onSignOut: () => void;

  type CodeRequest = { email: string; resendAvailableAt: number; enterCode: boolean };

  const resendDelay = 30_000;

  let request: CodeRequest | null = null;
  let email = "";
  let code = "";
  let name = "";
  let now = Date.now();
  let busy = false;
  let error = "";
  let notice = "";
  let emailField: HTMLInputElement;
  let codeField: HTMLInputElement;
  let nameField: HTMLInputElement;

  $: resendIn = request ? Math.max(0, Math.ceil((request.resendAvailableAt - now) / 1_000)) : 0;
  $: emailWait = request?.email === email.trim().toLowerCase() ? resendIn : 0;

  onMount(() => {
    if (needsName) {
      rememberRequest(null);
    } else {
      try {
        const saved = JSON.parse(sessionStorage.getItem(pendingCodeKey) ?? "null");
        if (typeof saved?.email === "string" && Number.isFinite(saved.resendAvailableAt) && typeof saved.enterCode === "boolean") {
          request = saved;
          email = saved.email;
        }
      } catch { /* The form also works without browser storage. */ }
    }
    void focusField();
    const clock = window.setInterval(() => { now = Date.now(); }, 1_000);
    return () => { window.clearInterval(clock); };
  });

  function rememberRequest(value: CodeRequest | null) {
    request = value;
    try {
      if (value) sessionStorage.setItem(pendingCodeKey, JSON.stringify(value));
      else sessionStorage.removeItem(pendingCodeKey);
    } catch { /* Browser storage is only needed to restore an in-progress sign-in. */ }
  }

  async function focusField() {
    await tick();
    if (needsName) nameField?.focus();
    else if (request?.enterCode) codeField?.focus();
    else emailField?.focus();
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

    const address = resending ? request?.email : email.trim().toLowerCase();
    if (!address || (request?.email === address && request.resendAvailableAt > Date.now())) return;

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
      if (sendError?.status === 429) {
        rememberRequest({ email: address, resendAvailableAt: now + cooldown, enterCode: resending });
        error = "Too many requests. Wait before requesting another code.";
      } else if (sendError) {
        error = "Couldn’t send a code. Try again.";
      } else {
        email = address;
        code = "";
        rememberRequest({ email: address, resendAvailableAt: now + cooldown, enterCode: true });
        if (resending) notice = "Code sent again.";
      }
    } catch {
      error = "Couldn’t send a code. Try again.";
    } finally {
      busy = false;
      void focusField();
    }
  }

  function submitEmail(event: SubmitEvent) {
    event.preventDefault();
    void sendCode(false);
  }

  function changeEmail() {
    if (!request) return;
    rememberRequest({ ...request, enterCode: false });
    code = "";
    error = "";
    notice = "";
    void focusField();
  }

  async function verifyCode(event: SubmitEvent) {
    event.preventDefault();
    if (busy || !request) return;

    error = "";
    notice = "";
    const otp = code.replace(/\s/g, "");
    if (!/^\d{6}$/.test(otp)) {
      error = "Enter the 6-digit code.";
      void focusField();
      return;
    }

    busy = true;
    try {
      const { data, error: verificationError } = await authClient.signIn.emailOtp({
        email: request.email,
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
        rememberRequest(null);
        onAuthenticated();
        return;
      } else {
        error = "Couldn’t verify the code. Try again.";
      }
    } catch {
      error = "Couldn’t verify the code. Try again.";
    } finally {
      busy = false;
      if (error) void focusField();
    }
  }

  async function saveName(event: SubmitEvent) {
    event.preventDefault();
    if (busy || signingOut) return;

    error = "";
    const displayName = name.trim();
    if (!displayName) {
      error = "Enter your name.";
      void focusField();
      return;
    }

    busy = true;
    try {
      const { error: updateError } = await authClient.updateUser({ name: displayName });
      if (updateError?.status === 401) {
        onSessionExpired();
      } else if (updateError?.status === 429) {
        error = "Too many attempts. Wait a moment, then try again.";
      } else if (updateError) {
        error = "Couldn’t save your name. Try again.";
      } else {
        onAuthenticated();
      }
    } catch {
      error = "Couldn’t save your name. Try again.";
    } finally {
      busy = false;
      if (error) void focusField();
    }
  }
</script>

{#if error}<p role="alert">{error}</p>{/if}
{#if notice}<p role="status">{notice}</p>{/if}

{#if needsName}
  <form class="sign-in" aria-labelledby="account-name-title" onsubmit={saveName}>
    <h2 id="account-name-title">Add your name</h2>
    <p>Printer owners will see this name when you send them a post.</p>
    <label for="account-name">Name</label>
    <input id="account-name" autocomplete="name" maxlength="120" required bind:this={nameField} bind:value={name} disabled={busy || signingOut} />
    <button type="submit" disabled={busy || signingOut}>Save and continue</button>
    <button type="button" disabled={busy || signingOut} onclick={onSignOut}>Sign out</button>
  </form>
{:else if request?.enterCode}
  <form class="sign-in" aria-labelledby="account-code-title" onsubmit={verifyCode}>
    <h2 id="account-code-title">Enter your code</h2>
    <p>We sent a code to <strong>{request.email}</strong>. Check your spam folder if it hasn’t arrived.</p>
    <label for="account-code">6-digit code</label>
    <input id="account-code" type="text" inputmode="numeric" autocomplete="one-time-code" maxlength="24" required bind:this={codeField} bind:value={code} disabled={busy} />
    <button type="submit" disabled={busy}>Continue</button>
    <div>
      <button type="button" onclick={() => sendCode(true)} disabled={busy || resendIn > 0}>
        {resendIn > 0 ? `Resend in ${resendIn}s` : "Resend code"}
      </button>
      <button type="button" onclick={changeEmail} disabled={busy}>Use a different email</button>
    </div>
  </form>
{:else}
  <form class="sign-in" aria-labelledby="account-email-title" onsubmit={submitEmail}>
    <h2 id="account-email-title">Continue with email</h2>
    <p>We’ll send you a code to sign in or create an account.</p>
    <label for="account-email">Email address</label>
    <input id="account-email" type="email" autocomplete="email" required bind:this={emailField} bind:value={email} disabled={busy} />
    <button type="submit" disabled={busy || emailWait > 0}>
      {busy ? "Sending…" : emailWait > 0 ? `Send code in ${emailWait}s` : "Send code"}
    </button>
  </form>
{/if}
