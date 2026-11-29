import type { ProxyViewV1_Serialize as ProxyViewV1 } from '@/services/bindings'

const BUILT_IN_TYPES = new Set([
  'direct',
  'reject',
  'rejectdrop',
  'pass',
  'compatible',
])

export async function waitForImportedNodes(
  readView: () => Promise<ProxyViewV1>,
  timeoutMs = 15_000,
  retryMs = 500,
): Promise<ProxyViewV1 | undefined> {
  const deadline = performance.now() + timeoutMs

  while (performance.now() < deadline) {
    let timeout: ReturnType<typeof setTimeout> | undefined
    try {
      const view = await Promise.race([
        readView(),
        new Promise<undefined>((resolve) => {
          timeout = setTimeout(
            resolve,
            Math.max(0, deadline - performance.now()),
          )
        }),
      ])
      if (!view) return undefined
      if (
        Object.values(view.records).some(
          (node) => !BUILT_IN_TYPES.has(node.type.toLowerCase()),
        )
      ) {
        return view
      }
    } catch {
      // The controller can briefly refuse requests while applying a config.
    } finally {
      clearTimeout(timeout)
    }

    const wait = Math.min(retryMs, deadline - performance.now())
    if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait))
  }
  return undefined
}
