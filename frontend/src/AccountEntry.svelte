<script lang="ts">
  import { onMount } from "svelte";

  export let loginUrl: string;
  export let signInError: string;
  export let rememberInvitation: () => void;
  let creatingAccount = false;
  const setupKey = "warmpost-account-setup";

  onMount(() => {
    try {
      const started = Number(sessionStorage.getItem(setupKey));
      creatingAccount = started > 0 && Date.now() - started < 24 * 60 * 60 * 1000;
    } catch { /* Account setup still works without browser storage. */ }
  });

  function startSetup() {
    rememberInvitation();
    creatingAccount = true;
    try { sessionStorage.setItem(setupKey, String(Date.now())); } catch { /* Optional return context. */ }
  }

  function backToSignIn() {
    creatingAccount = false;
    try { sessionStorage.removeItem(setupKey); } catch { /* Optional return context. */ }
  }
</script>

<section class="sign-in" aria-label="Warmpost account">
  {#if signInError === "verify-email"}
    <h2 role="alert">Verify your email to continue</h2>
    <p>Verify your email in your account settings, then return here and sign in.</p>
    <p><a href="/api/auth/account" target="_blank" rel="noopener noreferrer">Open account settings (new tab)</a></p>
  {:else if signInError}
    <p role="alert">{signInError === "unavailable" ? "Sign-in is temporarily unavailable. Please try again shortly." : signInError === "rate-limit" ? "Too many sign-in attempts. Wait a moment, then try again." : "Sign-in wasn’t completed. Please try again."}</p>
  {/if}
  {#if creatingAccount}
    <h2>Finish creating your account</h2>
    <ol>
      <li>Enter your details in the account tab and verify your email.</li>
      <li>Return to this tab and continue below. Adding a passkey is optional.</li>
    </ol>
    <a class="button-link" href={loginUrl} onclick={rememberInvitation}>Continue to Warmpost</a>
    <p><a href="/api/auth/signup" target="_blank" rel="noopener noreferrer" onclick={startSetup}>Reopen account setup (new tab)</a></p>
    <button type="button" onclick={backToSignIn}>Back to sign in</button>
  {:else}
    <a class="button-link" href={loginUrl} onclick={rememberInvitation}>Sign in to Warmpost</a>
    <p>You’ll return here after signing in.</p>
    <p>To use an email code, choose <strong>Other ways to sign in</strong>, then <strong>Email me a login code</strong> on the next page. You don’t need a passkey.</p>
    <p>New to Warmpost? <a href="/api/auth/signup" target="_blank" rel="noopener noreferrer" onclick={startSetup}>Create an account (new tab)</a>.</p>
    <details>
      <summary>Need help signing in?</summary>
      <p>Use the email address you registered with. Check your spam folder if the code hasn’t arrived, and enter it in the browser where you requested it.</p>
      <p>If you already have a passkey, you can use it on the sign-in page.</p>
    </details>
  {/if}
</section>
