import { useCallback, useMemo, useSyncExternalStore } from 'react'
import { MihomoWebSocket } from 'tauri-plugin-mihomo-api'

import { useRunState } from '@/store/app-store-context'

const MAX_CLOSED_CONNS_NUM = 500
const CONNECTION_UPDATE_THROTTLE_MS = 500
const CONNECTION_RECONNECT_DELAY_MS = 1_000

type ConnectionMetadata = IConnectionsItem['metadata']
type ConnectionListener = () => void

const metadataValue = (value?: string) => value || ''

const initConnData: ConnectionMonitorData = {
  uploadTotal: 0,
  downloadTotal: 0,
  activeConnections: [],
  closedConnections: [],
}

interface ConnectionMonitorData {
  uploadTotal: number
  downloadTotal: number
  activeConnections: IConnectionsItem[]
  closedConnections: IConnectionsItem[]
}

interface ConnectionSummaryPayload {
  count?: number
}

interface ConnectionSummaryData {
  activeConnectionCount: number
}

const initConnSummaryData: ConnectionSummaryData = {
  activeConnectionCount: 0,
}

let connectionData: ConnectionMonitorData = initConnData
let connectionSummary: ConnectionSummaryData = initConnSummaryData
let flushTimer: ReturnType<typeof setTimeout> | null = null
let pendingMessageData: string | null = null
let lastFlushAt = 0

const connectionListeners = new Set<ConnectionListener>()
const summaryListeners = new Set<ConnectionListener>()

const notifyConnectionListeners = () => {
  connectionListeners.forEach((listener) => listener())
}

const notifySummaryListeners = () => {
  summaryListeners.forEach((listener) => listener())
}

const sameMetadata = (left: ConnectionMetadata, right: ConnectionMetadata) =>
  metadataValue(left.network) === metadataValue(right.network) &&
  metadataValue(left.type) === metadataValue(right.type) &&
  metadataValue(left.host) === metadataValue(right.host) &&
  metadataValue(left.sourceIP) === metadataValue(right.sourceIP) &&
  metadataValue(left.sourcePort) === metadataValue(right.sourcePort) &&
  metadataValue(left.destinationPort) ===
    metadataValue(right.destinationPort) &&
  metadataValue(left.destinationIP) === metadataValue(right.destinationIP) &&
  metadataValue(left.remoteDestination) ===
    metadataValue(right.remoteDestination) &&
  metadataValue(left.process) === metadataValue(right.process) &&
  metadataValue(left.processPath) === metadataValue(right.processPath)

const normalizeMetadata = (
  metadata: ConnectionMetadata,
  previous?: ConnectionMetadata,
): ConnectionMetadata => {
  if (previous && sameMetadata(previous, metadata)) return previous

  return {
    network: metadata.network || '',
    type: metadata.type || '',
    host: metadata.host || '',
    sourceIP: metadata.sourceIP || '',
    sourcePort: metadata.sourcePort || '',
    destinationPort: metadata.destinationPort || '',
    destinationIP: metadata.destinationIP || '',
    remoteDestination: metadata.remoteDestination || '',
    process: metadata.process || '',
    processPath: metadata.processPath || '',
  }
}

const sameChains = (left: string[], right: string[]) => {
  if (left.length !== right.length) return false
  for (let i = 0; i < left.length; i++) {
    if (left[i] !== right[i]) return false
  }
  return true
}

const normalizeChains = (chains: string[], previous?: string[]) => {
  if (previous && sameChains(previous, chains)) return previous
  return chains.slice()
}

const normalizeConnection = (
  connection: IConnectionsItem,
  previous?: IConnectionsItem,
): IConnectionsItem => {
  const metadata = normalizeMetadata(connection.metadata, previous?.metadata)
  const chains = normalizeChains(connection.chains || [], previous?.chains)
  const upload = connection.upload ?? 0
  const download = connection.download ?? 0
  const curUpload = previous ? upload - previous.upload : 0
  const curDownload = previous ? download - previous.download : 0
  const rule = connection.rule || ''
  const rulePayload = connection.rulePayload || ''
  const start = connection.start || ''

  if (
    previous &&
    previous.metadata === metadata &&
    previous.chains === chains &&
    previous.upload === upload &&
    previous.download === download &&
    previous.curUpload === curUpload &&
    previous.curDownload === curDownload &&
    previous.rule === rule &&
    previous.rulePayload === rulePayload &&
    previous.start === start
  ) {
    return previous
  }

  return {
    id: connection.id,
    metadata,
    upload,
    download,
    start,
    chains,
    rule,
    rulePayload,
    curUpload,
    curDownload,
  }
}

const mergeConnectionSnapshot = (
  payload: IConnections,
  previous: ConnectionMonitorData = initConnData,
): ConnectionMonitorData => {
  const nextConnections = payload.connections ?? []
  const previousActive = previous.activeConnections ?? []
  const previousClosed = previous.closedConnections ?? []
  const sameOrder =
    nextConnections.length === previousActive.length &&
    nextConnections.every(
      (connection, i) => connection.id === previousActive[i].id,
    )
  let previousActiveById: Map<string, IConnectionsItem> | undefined

  if (!sameOrder) {
    previousActiveById = new Map()
    for (let i = 0; i < previousActive.length; i++) {
      const previousConnection = previousActive[i]
      previousActiveById.set(previousConnection.id, previousConnection)
    }
  }

  let activeConnections = sameOrder ? previousActive : []
  for (let i = 0; i < nextConnections.length; i++) {
    const connection = nextConnections[i]
    const previousConnection = sameOrder
      ? previousActive[i]
      : previousActiveById?.get(connection.id)
    previousActiveById?.delete(connection.id)
    const normalized = normalizeConnection(connection, previousConnection)
    if (activeConnections[i] === normalized) continue
    if (activeConnections === previousActive) {
      activeConnections = previousActive.slice()
    }
    activeConnections[i] = normalized
  }

  const uploadTotal = payload.uploadTotal ?? 0
  const downloadTotal = payload.downloadTotal ?? 0
  if (!previousActiveById?.size) {
    if (
      activeConnections === previousActive &&
      uploadTotal === previous.uploadTotal &&
      downloadTotal === previous.downloadTotal
    ) {
      return previous
    }
    return {
      uploadTotal,
      downloadTotal,
      activeConnections,
      closedConnections: previousClosed,
    }
  }

  const removedConnectionCount = previousActiveById.size
  const dropFromClosed = Math.max(
    0,
    previousClosed.length + removedConnectionCount - MAX_CLOSED_CONNS_NUM,
  )
  const closedConnections =
    dropFromClosed >= previousClosed.length
      ? []
      : previousClosed.slice(dropFromClosed)

  const keepFromRemoved = MAX_CLOSED_CONNS_NUM - closedConnections.length
  let skipRemoved = Math.max(0, removedConnectionCount - keepFromRemoved)

  for (let i = 0; i < previousActive.length; i++) {
    const connection = previousActive[i]
    if (!previousActiveById.has(connection.id)) continue
    if (skipRemoved > 0) {
      skipRemoved -= 1
      continue
    }
    closedConnections.push(connection)
  }

  return {
    uploadTotal,
    downloadTotal,
    activeConnections,
    closedConnections,
  }
}

const mergeConnectionSummary = (
  payload: ConnectionSummaryPayload,
): ConnectionSummaryData => ({
  activeConnectionCount: payload.count ?? 0,
})

const flushPendingMessage = () => {
  flushTimer = null
  const messageData = pendingMessageData
  pendingMessageData = null
  if (!messageData || connectionListeners.size === 0) return

  let payload: IConnections
  try {
    payload = JSON.parse(messageData) as IConnections
  } catch (err) {
    console.error('[Connections] Failed to parse websocket payload', err)
    return
  }

  lastFlushAt = Date.now()

  const nextData = mergeConnectionSnapshot(payload, connectionData)
  if (nextData === connectionData) return
  connectionData = nextData
  notifyConnectionListeners()
}

const enqueueConnectionMessage = (messageData: string) => {
  pendingMessageData = messageData
  if (flushTimer) return

  const elapsed = Date.now() - lastFlushAt
  if (elapsed >= CONNECTION_UPDATE_THROTTLE_MS) {
    flushPendingMessage()
    return
  }

  flushTimer = window.setTimeout(
    flushPendingMessage,
    CONNECTION_UPDATE_THROTTLE_MS - elapsed,
  )
}

const clearPendingMessage = () => {
  pendingMessageData = null
  if (flushTimer) {
    window.clearTimeout(flushTimer)
    flushTimer = null
  }
}

interface SocketSupervisor {
  start: (generation: string) => void
  stopIfIdle: () => void
  owns: (generation: string | null) => boolean
}

const createSocketSupervisor = (options: {
  listeners: Set<ConnectionListener>
  connectSocket: () => Promise<MihomoWebSocket>
  onText: (data: string) => void
  closeLogLabel: string
  onIdle?: () => void
  onGenerationChange: () => void
}): SocketSupervisor => {
  const {
    listeners,
    connectSocket,
    onText,
    closeLogLabel,
    onIdle,
    onGenerationChange,
  } = options
  const hasSubscribers = () => listeners.size > 0
  let socket: MihomoWebSocket | null = null
  let generation: string | null = null
  let epoch = 0
  let connectingEpoch: number | null = null
  let reconnectTimer: ReturnType<typeof setTimeout> | null = null

  const clearReconnectTimer = () => {
    if (!reconnectTimer) return
    window.clearTimeout(reconnectTimer)
    reconnectTimer = null
  }

  const closeSocket = async () => {
    const current = socket
    socket = null
    if (!current) return

    try {
      await current.close()
    } catch (err) {
      console.warn(`Failed to close ${closeLogLabel} websocket`, err)
    }
  }

  const scheduleReconnect = (expectedEpoch: number) => {
    if (expectedEpoch !== epoch || !hasSubscribers()) return
    if (reconnectTimer) return
    reconnectTimer = window.setTimeout(() => {
      reconnectTimer = null
      if (expectedEpoch === epoch) void connect()
    }, CONNECTION_RECONNECT_DELAY_MS)
  }

  const reconnect = async (expectedEpoch: number) => {
    if (expectedEpoch !== epoch || !hasSubscribers()) return
    await closeSocket()
    scheduleReconnect(expectedEpoch)
  }

  const connect = async () => {
    const expectedEpoch = epoch
    if (socket || connectingEpoch === expectedEpoch) return
    if (!hasSubscribers()) return

    clearReconnectTimer()
    connectingEpoch = expectedEpoch

    try {
      const connected = await connectSocket()
      if (expectedEpoch !== epoch || !hasSubscribers()) {
        await connected.close()
        return
      }
      socket = connected
      connected.addListener((message) => {
        if (expectedEpoch !== epoch || socket !== connected) return
        if (message.type !== 'Text') return
        if (message.data.startsWith('Websocket error')) {
          void reconnect(expectedEpoch)
          return
        }

        onText(message.data)
      })
    } catch {
      scheduleReconnect(expectedEpoch)
    } finally {
      if (connectingEpoch === expectedEpoch) connectingEpoch = null
    }
  }

  return {
    start: (nextGeneration) => {
      if (generation !== nextGeneration) {
        generation = nextGeneration
        epoch += 1
        clearReconnectTimer()
        void closeSocket()
        onGenerationChange()
      }
      void connect()
    },
    stopIfIdle: () => {
      if (hasSubscribers()) return

      epoch += 1
      onIdle?.()
      clearReconnectTimer()
      void closeSocket()
    },
    owns: (expectedGeneration) =>
      expectedGeneration !== null && generation === expectedGeneration,
  }
}

const handleSummaryText = (messageData: string) => {
  let payload: ConnectionSummaryPayload
  try {
    payload = JSON.parse(messageData) as ConnectionSummaryPayload
  } catch (err) {
    console.error(
      '[Connections] Failed to parse connections count payload',
      err,
    )
    return
  }

  if (connectionSummary.activeConnectionCount === (payload.count ?? 0)) return

  connectionSummary = mergeConnectionSummary(payload)
  notifySummaryListeners()
}

const connectionSupervisor = createSocketSupervisor({
  listeners: connectionListeners,
  connectSocket: () => MihomoWebSocket.connect_connections(),
  onText: enqueueConnectionMessage,
  closeLogLabel: 'connection',
  onIdle: clearPendingMessage,
  onGenerationChange: () => {
    clearPendingMessage()
    connectionData = initConnData
    notifyConnectionListeners()
  },
})

const summarySupervisor = createSocketSupervisor({
  listeners: summaryListeners,
  connectSocket: () => MihomoWebSocket.connect_connections_count(),
  onText: handleSummaryText,
  closeLogLabel: 'connections count',
  onGenerationChange: () => {
    connectionSummary = initConnSummaryData
    notifySummaryListeners()
  },
})

const subscribeConnectionData = (
  listener: ConnectionListener,
  generation: string,
) => {
  connectionListeners.add(listener)
  connectionSupervisor.start(generation)
  return () => {
    connectionListeners.delete(listener)
    connectionSupervisor.stopIfIdle()
  }
}

const subscribeConnectionSummary = (
  listener: ConnectionListener,
  generation: string,
) => {
  summaryListeners.add(listener)
  summarySupervisor.start(generation)
  return () => {
    summaryListeners.delete(listener)
    summarySupervisor.stopIfIdle()
  }
}

const clearClosedConnectionData = () => {
  if (connectionData.closedConnections.length === 0) return
  connectionData = {
    ...connectionData,
    closedConnections: [],
  }
  notifyConnectionListeners()
}

export const useConnectionData = (options?: { enabled?: boolean }) => {
  const enabled = options?.enabled ?? true
  const generation = useRunState()?.coreConnectionGeneration ?? null
  const subscribe = useCallback(
    (listener: ConnectionListener) =>
      enabled && generation !== null
        ? subscribeConnectionData(listener, generation)
        : () => {},
    [enabled, generation],
  )
  const getConnectionSnapshot = useCallback(
    () =>
      connectionSupervisor.owns(generation) ? connectionData : initConnData,
    [generation],
  )
  const data = useSyncExternalStore(
    subscribe,
    getConnectionSnapshot,
    getConnectionSnapshot,
  )
  const response = useMemo(() => ({ data }), [data])
  const clearClosedConnections = useCallback(() => {
    clearClosedConnectionData()
  }, [])

  return {
    response,
    clearClosedConnections,
  }
}

export const useConnectionSummaryData = (options?: { enabled?: boolean }) => {
  const enabled = options?.enabled ?? true
  const generation = useRunState()?.coreConnectionGeneration ?? null
  const subscribe = useCallback(
    (listener: ConnectionListener) =>
      enabled && generation !== null
        ? subscribeConnectionSummary(listener, generation)
        : () => {},
    [enabled, generation],
  )
  const getConnectionSummarySnapshot = useCallback(
    () =>
      summarySupervisor.owns(generation)
        ? connectionSummary
        : initConnSummaryData,
    [generation],
  )
  const data = useSyncExternalStore(
    subscribe,
    getConnectionSummarySnapshot,
    getConnectionSummarySnapshot,
  )
  const response = useMemo(() => ({ data }), [data])

  return {
    response,
  }
}
