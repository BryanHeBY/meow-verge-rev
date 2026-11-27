import { getCurrentWindow } from '@tauri-apps/api/window'
import { useEffect, useRef } from 'react'

import { showNotice, syncSidecarFailure } from '@/services/notice-service'
import {
  usePendingFailureList,
  useSidecarFailure,
} from '@/store/app-store-context'

/** Return whether a native window is visible and not minimized; fail closed. */
const windowIsWatched = async () => {
  const window = getCurrentWindow()
  try {
    const [visible, minimized] = await Promise.all([
      window.isVisible(),
      window.isMinimized(),
    ])
    return visible && !minimized
  } catch (error) {
    console.warn('[pending-failures] window state unavailable:', error)
    return false
  }
}

/** Show each pending failure sequence once when the window can be read. */
export const usePendingFailures = () => {
  const failures = usePendingFailureList()
  const sidecarFailure = useSidecarFailure()
  const shownSequencesRef = useRef(new Map<string, number>())

  useEffect(() => {
    if (sidecarFailure) syncSidecarFailure(sidecarFailure)
  }, [sidecarFailure])

  useEffect(() => {
    void windowIsWatched().then((watched) => {
      if (!watched) return
      for (const failure of failures) {
        const shown = shownSequencesRef.current.get(failure.code)
        if (shown !== undefined && shown >= failure.sequence) continue
        shownSequencesRef.current.set(failure.code, failure.sequence)
        showNotice.error({ code: failure.code, detail: failure.detail })
      }
    })
  }, [failures])
}
