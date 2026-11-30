import { MihomoWebSocket } from 'tauri-plugin-mihomo-api'

import { useRunState } from '@/store/app-store-context'

import { useMihomoWsSubscription } from './use-mihomo-ws-subscription'

export interface IMemoryUsageItem {
  inuse: number
  oslimit?: number
}

const FALLBACK_MEMORY_USAGE: IMemoryUsageItem = { inuse: 0 }
const DUPLICATE_MEMORY_WINDOW_MS = 50

export const useMemoryData = (options?: { enabled?: boolean }) => {
  const enabled = options?.enabled ?? true
  const generation = useRunState()?.coreConnectionGeneration ?? null

  const { response, refresh } = useMihomoWsSubscription<IMemoryUsageItem>({
    subscriptionKey: enabled ? 'getClashMemory' : null,
    connectionGeneration: generation,
    fallbackData: FALLBACK_MEMORY_USAGE,
    connect: () => MihomoWebSocket.connect_memory(),
    throttleMs: 500,
    setupHandlers: ({ next, scheduleReconnect }) => {
      let lastMemorySignature = ''
      let lastMemoryTimestamp = 0
      return {
        handleMessage: (data) => {
          if (data.startsWith('Websocket error')) {
            void scheduleReconnect()
            return
          }

          try {
            const parsed = JSON.parse(data) as IMemoryUsageItem
            const now = Date.now()
            const signature = `${parsed.inuse}:${parsed.oslimit ?? ''}`
            if (
              signature === lastMemorySignature &&
              now - lastMemoryTimestamp <= DUPLICATE_MEMORY_WINDOW_MS
            ) {
              return
            }
            lastMemorySignature = signature
            lastMemoryTimestamp = now
            next(parsed)
          } catch {}
        },
      }
    },
  })

  return { response, refreshGetClashMemory: refresh }
}
