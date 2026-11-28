import { useMemo } from 'react'

import { useSystemState } from '@/hooks/use-system-state'
import { nativeServiceAvailability } from '@/services/native-service-ui'
import getSystem from '@/utils/get-system'

export function useLinuxNativeService() {
  const platform = getSystem()
  const state = useSystemState()
  return {
    platform,
    ...state,
    availability: useMemo(
      () =>
        nativeServiceAvailability(
          platform,
          state.isLoading ? null : state.runState,
        ),
      [platform, state.isLoading, state.runState],
    ),
  }
}
