export function resendSender({ apiKey, emailFrom, fetchEmail = fetch }) {
  return async ({ email, otp }) => {
    const response = await fetchEmail('https://api.resend.com/emails', {
      method: 'POST',
      headers: { Authorization: `Bearer ${apiKey}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({
        from: emailFrom,
        to: [email],
        subject: 'Your Warmpost sign-in code',
        text: `Your Warmpost sign-in code is ${otp}.\n\nIt expires in 5 minutes.`,
      }),
      redirect: 'error',
      signal: AbortSignal.timeout(5_000),
    });
    await response.body?.cancel();
    if (!response.ok) throw new Error('Email provider rejected the request.');
  };
}
