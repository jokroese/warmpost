<script lang="ts">
  export let loginUrl: string;
  export let signInError: string;
  export let rememberInvitation: () => void;
  let creating = false;
</script>

<section class="sign-in" aria-label="Warmpost account">
  {#if signInError === "verify-email"}
    <h2 role="alert">Verify your email to continue</h2>
    <p>Open your account settings, verify your email address, then return here to sign in.</p>
    <a href="/api/auth/account" target="_blank" rel="noopener noreferrer">Open account settings (new tab)</a>
  {:else if signInError}
    <p role="alert">{signInError === "unavailable" ? "Sign-in is temporarily unavailable. Please try again shortly." : signInError === "rate-limit" ? "Too many sign-in attempts. Wait a moment, then try again." : "Sign-in wasn’t completed. Please try again."}</p>
  {/if}
  {#if creating}
    <h2>Create your Warmpost account</h2>
    <ol>
      <li>Create your account in the tab that opened.</li>
      <li>Verify your email address and save a passkey when asked.</li>
      <li>Return here and continue to Warmpost.</li>
    </ol>
    <p><a href="/api/auth/signup" target="_blank" rel="noopener noreferrer">Reopen account setup (new tab)</a></p>
    <a class="button-link" href={loginUrl} onclick={rememberInvitation}>Continue to Warmpost</a>
    <button type="button" onclick={() => { creating = false; }}>Back to sign in</button>
  {:else}
    <a class="button-link" href={loginUrl} onclick={rememberInvitation}>Sign in</a>
    <p>New to Warmpost? <a href="/api/auth/signup" target="_blank" rel="noopener noreferrer" onclick={() => { rememberInvitation(); creating = true; }}>Create an account</a> (opens in a new tab).</p>
    <details>
      <summary>Need help signing in?</summary>
      <p>Use your passkey to sign in. If you can’t use it, choose <strong>Other ways to sign in</strong>, then <strong>Email me a login code</strong> on the next screen.</p>
    </details>
  {/if}
</section>
