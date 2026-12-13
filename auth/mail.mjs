export class EmailDeliveryError extends Error {}

const networkCodes = new Set([
  'ENOTFOUND', 'EAI_AGAIN', 'ECONNREFUSED', 'ECONNRESET',
  'ETIMEDOUT', 'UND_ERR_CONNECT_TIMEOUT', 'CERT_HAS_EXPIRED',
  'UNABLE_TO_VERIFY_LEAF_SIGNATURE',
]);

export function deliveryDiagnostic(error) {
  return error instanceof EmailDeliveryError ? error.message : 'Unknown delivery failure.';
}

export function resendSender({ apiKey, emailFrom, fetchEmail = fetch }) {
  return async ({ email, otp }) => {
    let response;
    try {
      response = await fetchEmail('https://api.resend.com/emails', {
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
    } catch (error) {
      if (error?.name === 'TimeoutError' || error?.name === 'AbortError') {
        throw new EmailDeliveryError('Resend request timed out after 5 seconds.');
      }
      const code = error?.cause?.code ?? error?.code;
      throw new EmailDeliveryError(networkCodes.has(code)
        ? `Resend connection failed (${code}).`
        : 'Resend connection failed.');
    }
    await response.body?.cancel();
    if (!response.ok) {
      throw new EmailDeliveryError(`Resend returned HTTP ${response.status}. Check the failed POST /emails request in Resend Logs.`);
    }
  };
}
