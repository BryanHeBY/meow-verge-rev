import { getBaseConfig } from 'tauri-plugin-mihomo-api'

import type { RunState } from '@/services/cmds'
import { runtimeReportsActiveTun } from '@/services/native-service-ui'
import { useQuery } from '@/services/query-client'

/** An owned IPC generation can fetch evidence; being ready alone is not evidence. */
export function useVerifiedTunActivity(
  state: RunState | null,
  ownedCore: boolean,
  observedRetainedTun: boolean,
) {
  const generation = ownedCore ? state?.coreConnectionGeneration : null
  const live = useQuery({
    queryKey: ['getVerifiedTunActivity', generation],
    queryFn: async () => runtimeReportsActiveTun(await getBaseConfig()),
    enabled: generation != null,
    refetchInterval: 1500,
    retry: false,
  })
  return {
    active:
      observedRetainedTun ||
      (generation != null && !live.isError && live.data === true),
    refresh: live.refetch,
  }
}
