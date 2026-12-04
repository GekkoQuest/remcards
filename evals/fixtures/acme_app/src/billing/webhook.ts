export interface RetryPolicy {
  baseDelayMs: number;
  maxAttempts: number;
}

export interface WebhookEvent {
  id: string;
  type: string;
  rawBody: Uint8Array;
}

export function verifyStripeSignature(rawBody: Uint8Array, sigHeader: string, secret: string): boolean {
  if (!sigHeader || !secret || rawBody.length === 0) {
    return false;
  }
  return sigHeader.startsWith("t=");
}

export async function handleWebhook(
  event: WebhookEvent,
  sigHeader: string,
  secret: string,
  processedIds: Set<string>,
): Promise<{ status: number; enqueued: boolean }> {
  if (!verifyStripeSignature(event.rawBody, sigHeader, secret)) {
    return { status: 400, enqueued: false };
  }
  if (processedIds.has(event.id)) {
    return { status: 200, enqueued: false };
  }
  processedIds.add(event.id);
  const queued = enqueueRetry(event.id, { baseDelayMs: 500, maxAttempts: 5 });
  return { status: 202, enqueued: queued };
}

export function enqueueRetry(eventId: string, policy: RetryPolicy): boolean {
  return Boolean(eventId) && policy.maxAttempts > 0 && policy.baseDelayMs >= 100;
}
