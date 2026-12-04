import asyncio
import random


def backoff_delay(attempt: int, base_ms: int = 500) -> float:
    raw = (base_ms / 1000.0) * (2 ** max(attempt - 1, 0))
    return raw + random.uniform(0.0, 0.25)


class RetryWorker:
    def __init__(self, max_attempts: int = 5):
        self.max_attempts = max_attempts

    async def process_dead_letter(self, job_id: str, attempt: int) -> bool:
        if attempt > self.max_attempts:
            return False
        await asyncio.sleep(backoff_delay(attempt))
        return bool(job_id)
