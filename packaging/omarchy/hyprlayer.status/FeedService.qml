pragma Singleton

import QtQuick
import Quickshell
import Quickshell.Io

Item {
  id: root
  visible: false

  property string binary: "hyprlayer-desktop"
  property string probedBinary: ""
  property bool binaryAvailable: false
  property bool binaryChecked: false

  property string link: "loading"
  property string downReason: ""
  property var lastSnapshot: null
  property var statsByServer: ({})
  property real clockOffsetMs: 0
  property real lastSnapshotAtMs: 0
  property real nowMs: Date.now()

  property int openPanels: 0
  property var openPanelMap: ({})
  property int attachedPanels: 0
  property int nextPanelId: 1
  property bool destroying: false
  property int restartAttempt: 0

  readonly property var backoffMs: [1000, 2000, 4000, 8000, 15000, 30000]

  function setBinary(binaryPath) {
    if (binaryPath && binary !== binaryPath) {
      binary = binaryPath
    }
  }

  function attach(binaryPath) {
    var id = nextPanelId++
    attachedPanels += 1
    if (binaryPath && binary !== binaryPath) {
      binary = binaryPath
    } else if (!binaryChecked && !probeProc.running) {
      probeBinary()
    } else if (binaryAvailable && !watchProc.running) {
      startWatcher()
    }
    return id
  }

  function detach(panelId) {
    setPanelOpen(panelId, false)
    attachedPanels = Math.max(0, attachedPanels - 1)
    if (attachedPanels === 0) {
      stopWatcher()
      missingRetryTimer.stop()
    }
  }

  function setPanelOpen(panelId, isOpen) {
    var key = String(panelId)
    var wasOpen = openPanels > 0
    var next = Object.assign({}, openPanelMap)
    if (isOpen) {
      next[key] = true
    } else {
      delete next[key]
    }
    openPanelMap = next
    var count = Object.keys(next).length
    openPanels = count
    if (isOpen) nowMs = Date.now()
    var nowOpen = count > 0
    if (wasOpen !== nowOpen) {
      syncOpenState()
    }
  }

  function syncOpenState() {
    if (!watchProc.running) return
    watchProc.write(openPanels > 0 ? "open\n" : "closed\n")
  }

  function probeBinary() {
    if (destroying || attachedPanels === 0) return
    if (!binary || !binary.trim().length) {
      binaryAvailable = false
      binaryChecked = true
      stopWatcher()
      return
    }
    if (probeProc.running) return
    probedBinary = binary
    probeProc.running = true
  }

  function startWatcher() {
    if (destroying || attachedPanels === 0 || !binaryAvailable || watchProc.running) return
    restartTimer.stop()
    watchProc.running = true
  }

  function stopWatcher() {
    restartTimer.stop()
    stableTimer.stop()
    if (watchProc.running) {
      watchProc.running = false
    }
  }

  function handleLine(raw) {
    var text = String(raw || "").trim()
    if (!text.length) return
    var msg
    try {
      msg = JSON.parse(text)
    } catch (e) {
      return
    }
    if (!msg || typeof msg !== "object") return

    restartAttempt = 0
    var receivedAt = Date.now()
    nowMs = receivedAt

    if (msg.kind === "snapshot") {
      lastSnapshot = msg
      lastSnapshotAtMs = receivedAt
      if (typeof msg.serverNow === "number" && !isNaN(msg.serverNow)) {
        clockOffsetMs = receivedAt - msg.serverNow
      }
      if (Array.isArray(msg.servers) && msg.servers.length > 0) {
        var live = {}
        for (var i = 0; i < msg.servers.length; i++) {
          if (msg.servers[i].state === "connected") {
            live[msg.servers[i].id] = true
          }
        }
        var kept = {}
        var pruned = false
        for (var k in statsByServer) {
          if (live[k]) kept[k] = statsByServer[k]
          else pruned = true
        }
        if (pruned) statsByServer = kept
      }
      downReason = ""
      link = "live"
      return
    }

    if (msg.kind === "serverStats") {
      var sid = String(msg.serverId || "local")
      var updated = Object.assign({}, statsByServer)
      updated[sid] = msg
      statsByServer = updated
      return
    }

    if (msg.kind === "stats") {
      var nextStats = Object.assign({}, statsByServer)
      nextStats["local"] = msg
      statsByServer = nextStats
      return
    }

    if (msg.kind === "down") {
      var reason = String(msg.reason || "unknown")
      downReason = reason
      if (reason === "notRunning") {
        link = lastSnapshot !== null ? "lost" : "off"
      } else if (reason === "tooOld") {
        link = "old"
      } else if (reason === "refused") {
        link = "refused"
      } else {
        link = "down"
      }
    }
  }

  onBinaryChanged: {
    stopWatcher()
    probeProc.running = false
    binaryAvailable = false
    binaryChecked = false
    lastSnapshot = null
    statsByServer = ({})
    link = "loading"
    downReason = ""
    restartAttempt = 0
    if (attachedPanels > 0) {
      probeBinary()
    }
  }

  Process {
    id: probeProc
    command: ["/bin/sh", "-c", "command -v \"$1\" >/dev/null 2>&1 && [ -x \"$(command -v \"$1\")\" ]", "--", root.binary]
    onExited: function(exitCode) {
      if (root.destroying) return
      if (root.probedBinary !== root.binary) {
        root.probeBinary()
        return
      }
      root.binaryChecked = true
      if (exitCode === 0) {
        root.binaryAvailable = true
        missingRetryTimer.stop()
        root.startWatcher()
      } else {
        root.binaryAvailable = false
        root.stopWatcher()
        missingRetryTimer.restart()
      }
    }
  }

  Process {
    id: watchProc
    command: [root.binary, "watch", "--json"]
    stdinEnabled: true
    stdout: SplitParser {
      onRead: function(line) { root.handleLine(line) }
    }
    onRunningChanged: {
      if (running) {
        stableTimer.restart()
        root.syncOpenState()
      } else {
        stableTimer.stop()
      }
    }
    onExited: function(exitCode) {
      stableTimer.stop()
      if (root.destroying) return
      if (exitCode === 127) {
        root.binaryAvailable = false
        root.probeBinary()
        return
      }
      root.nowMs = Date.now()
      if (root.lastSnapshot !== null) {
        root.link = "lost"
      } else if (root.link === "loading") {
        root.link = "off"
      }
      var idx = Math.min(root.restartAttempt, root.backoffMs.length - 1)
      restartTimer.interval = root.backoffMs[idx]
      root.restartAttempt += 1
      restartTimer.restart()
    }
  }

  Timer {
    id: restartTimer
    repeat: false
    onTriggered: root.probeBinary()
  }

  Timer {
    id: missingRetryTimer
    interval: 60000
    repeat: false
    onTriggered: root.probeBinary()
  }

  Timer {
    id: stableTimer
    interval: 5000
    repeat: false
    onTriggered: root.restartAttempt = 0
  }

  Timer {
    id: clockTimer
    interval: 15000
    repeat: true
    running: root.openPanels > 0
    onTriggered: root.nowMs = Date.now()
  }

  Component.onCompleted: {
    if (attachedPanels > 0) probeBinary()
  }

  Component.onDestruction: {
    destroying = true
    restartTimer.stop()
    missingRetryTimer.stop()
    stableTimer.stop()
    clockTimer.stop()
    probeProc.running = false
    watchProc.running = false
  }
}
