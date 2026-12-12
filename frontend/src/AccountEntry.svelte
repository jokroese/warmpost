<script lang="ts">
  export let loginUrl: string;
  export let signInError: string;
  export let rememberInvitation: () => void;
  let entry: "signin" | "signup" | "email" = "signin";
</script>

<section class="sign-in" aria-label="Warmpost account">
  {#if signInError === "verify-email"}
    <h2 role="alert">Verify your email to continue</h2>
    <p>Open your account settings, verify your email address, then return here to sign in.</p>
    <a href="/api/auth/account" target="_blank" rel="noopener noreferrer">Open account settings (new tab)</a>
  {:else if signInError}
    <p role="alert">{signInError === "unavailable" ? "Sign-in is temporarily unavailable. Please try again shortly." : signInError === "rate-limit" ? "Too many sign-in attempts. Wait a moment, then try again." : "Sign-in wasn’t completed. Please try again."}</p>
  {/if}
  {#if entry !== "signin"}
    <h2>{entry === "signup" ? "Create your Warmpost account" : "Sign in with an email code"}</h2>
    <ol>
      {#if entry === "signup"}
        <li>Create your account in the tab that opened.</li>
        <li>Verify your email address. You can skip adding a passkey.</li>
      {:else}
        <li>Enter your email address in the tab that opened and request a code.</li>
        <li>Enter the code from your email. If you’re already signed in, you can continue here straight away.</li>
      {/if}
      <li>Return here and continue to Warmpost.</li>
    </ol>
    <p><a href={entry === "signup" ? "/api/auth/signup" : "/api/auth/email"} target="_blank" rel="noopener noreferrer">{entry === "signup" ? "Reopen account setup" : "Reopen email sign-in"} (new tab)</a></p>
    <a class="button-link" href={loginUrl} onclick={rememberInvitation}>Continue to Warmpost</a>
    <button type="button" onclick={() => { entry = "signin"; }}>Back to sign in</button>
  {:else}
    <a class="button-link" href="/api/auth/email" target="_blank" rel="noopener noreferrer" onclick={() => { rememberInvitation(); entry = "email"; }}>Sign in with email</a>
    <p>Enter a code sent to your email. Opens in a new tab.</p>
    <p>New to Warmpost? <a href="/api/auth/signup" target="_blank" rel="noopener noreferrer" onclick={() => { rememberInvitation(); entry = "signup"; }}>Create an account</a> (opens in a new tab).</p>
    <details>
      <summary>Need help signing in?</summary>
      <p>Use the email address you registered with, and check your spam folder if the code hasn’t arrived.</p>
      <p>Already have a passkey? <a href={loginUrl} onclick={rememberInvitation}>Sign in with a passkey</a>.</p>
    </details>
  {/if}
</section>
