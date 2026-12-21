// Small helpers over the Orca host that the worker's modules share.
import type { OrcaWorkerApi } from 'orca/worker'

export function errorMessage(cause: unknown): string {
  return cause instanceof Error ? cause.message : String(cause)
}

/** The cuenv to list and run tasks with. */
export async function executable(orca: OrcaWorkerApi): Promise<string> {
  const configured = await orca.settings.get('cuenvPath')
  return (typeof configured === 'string' && configured.trim()) || 'cuenv'
}
