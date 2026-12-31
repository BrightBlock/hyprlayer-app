import QtQuick
import QtQuick.Controls
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui

Panel {
  id: root
  ipcTarget: "hyprlayer.status"
  manageIpc: false
  implicitWidth: vertical ? barSize : button.implicitWidth
  implicitHeight: button.implicitHeight

  readonly property string binary: String(setting("binary", "hyprlayer-server") || "hyprlayer-server")
  readonly property string appCommand: String(setting("appCommand", "hyprlayer-desktop") || "hyprlayer-desktop")

  readonly property bool vertical: bar ? bar.vertical : false
  readonly property int barSize: bar ? bar.barSize : Style.bar.sizeHorizontal
  readonly property color foreground: Commons.Color.popups.text
  readonly property color urgent: bar ? bar.urgent : Commons.Color.urgent
  readonly property color dim: Util.mix(
    foreground,
    Commons.Color.popups.background,
    Commons.Color.popups.background.hslLightness > 0.5 ? 0.12 : 0.27
  )
  readonly property color track: Style.selectedFillFor(foreground, Commons.Color.accent)
  readonly property string fontFamily: bar ? bar.fontFamily : Style.font.family

  property string link: "loading"
  property string downReason: ""
  property var lastSnapshot: null
  property var hostStats: null
  property real clockOffsetMs: 0
  property real lastSnapshotAtMs: 0
  property real nowMs: Date.now()

  property string section: ""
  property bool userCollapsedServer: false
  property int cursor: -1
  property bool destroying: false
  property int restartAttempt: 0

  readonly property var backoffMs: [1000, 2000, 4000, 8000, 15000, 30000]
  readonly property var kinds: ({
    question:      { glyph: "󰘥", label: "Question" },
    permission:    { glyph: "󰌾", label: "Needs approval" },
    goalWaiting:   { glyph: "󰘥", label: "Goal needs input" },
    goalPaused:    { glyph: "󰏥", label: "Goal paused" },
    mergeOk:       { glyph: "󰘬", label: "Merge needs your OK" },
    mergeStopped:  { glyph: "󰏥", label: "Merge queue stopped" },
    mergeFailed:   { glyph: "󰅙", label: "Checks failed" },
    mergeConflict: { glyph: "󰘭", label: "Merge conflict" }
  })

  function kindInfo(kind) {
    return kinds[kind] || { glyph: "󰀨", label: "Needs attention" }
  }

  function stageLabel(stage) {
    if (!stage || typeof stage !== "string") return ""
    var s = stage.trim()
    if (!s.length) return ""
    return s.charAt(0).toUpperCase() + s.slice(1)
  }

  function serverNowMs() {
    return nowMs - clockOffsetMs
  }

  function ageMs(sinceMs) {
    if (sinceMs === undefined || sinceMs === null || isNaN(sinceMs)) return ""
    var sec = Math.max(0, (serverNowMs() - sinceMs) / 1000)
    return ageSeconds(sec)
  }

  function ageSeconds(s) {
    if (s === undefined || s === null || isNaN(s) || s < 0) return ""
    if (s < 60) return "<1m"
    var m = Math.floor(s / 60)
    var h = Math.floor(m / 60)
    var d = Math.floor(h / 24)
    if (d > 0) return d + "d " + (h % 24) + "h"
    if (h > 0) return h + "h " + (m % 60) + "m"
    return m + "m"
  }

  function shortAgoMs(tsMs) {
    var a = ageMs(tsMs)
    if (!a) return ""
    return a.split(" ")[0] + " ago"
  }

  function formatGiB(bytes) {
    var gb = bytes / 1073741824
    return Commons.I18n.formatNumber(gb, gb < 10 ? 1 : 0)
  }

  function clamp(v, a, b) {
    return Math.max(a, Math.min(b, v))
  }

  function queueText(q) {
    if (!q) return ""
    var parts = []
    if (q.planned > 0) parts.push(q.planned + " planned")
    if (q.merging > 0) parts.push(q.merging + " to merge")
    return parts.join(" · ")
  }

  function queueFrontText(front) {
    if (!front || !front.title) return ""
    if (front.state === "stopped") return "Stopped: " + front.title
    if (front.state === "running") return "Running: " + front.title
    if (front.state === "queued") return "Next: " + front.title
    return front.title
  }

  function syncOpenState() {
    if (!watchProc.running) return
    watchProc.write(root.opened ? "open\n" : "closed\n")
  }

  function startWatcher() {
    if (destroying || watchProc.running) return
    restartTimer.stop()
    watchProc.running = true
  }

  function openApp() {
    if (!appCommand) return
    Quickshell.execDetached([appCommand])
    root.close()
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
      downReason = ""
      link = "live"
      if (section && section !== "projects" && section !== "queue" && section !== "server") {
        var expandable = (msg.projects || []).some(function(p) {
          var items = (Array.isArray(p.needs) ? p.needs.length : 0) + (Array.isArray(p.running) ? p.running.length : 0)
          return p.path === section && items > 1
        })
        if (!expandable) section = ""
      }
      if (cursor >= stops) cursor = stops - 1
      return
    }

    if (msg.kind === "stats") {
      hostStats = msg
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
    onExited: function() {
      stableTimer.stop()
      if (root.destroying) return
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
    onTriggered: root.startWatcher()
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
    running: root.opened
    onTriggered: root.nowMs = Date.now()
  }

  onOpenedChanged: {
    nowMs = Date.now()
    if (opened) {
      cursor = -1
    }
    syncOpenState()
  }

  Component.onCompleted: startWatcher()

  Component.onDestruction: {
    destroying = true
    restartTimer.stop()
    stableTimer.stop()
    clockTimer.stop()
    watchProc.running = false
  }

  // ---- snapshot projection ------------------------------------------------
  readonly property var projects: {
    if (!lastSnapshot || !Array.isArray(lastSnapshot.projects)) return []
    return lastSnapshot.projects.map(function(p) {
      return {
        path: p.path || "",
        name: p.name || p.path || "",
        headline: p.headline || null,
        needs: Array.isArray(p.needs) ? p.needs : [],
        running: Array.isArray(p.running) ? p.running : [],
        queue: p.queue || { planned: 0, merging: 0, stopped: false, front: null },
        lastActiveAt: p.lastActiveAt
      }
    })
  }

  readonly property int totalProjects: lastSnapshot && typeof lastSnapshot.totalProjects === "number"
    ? lastSnapshot.totalProjects
    : projects.length
  readonly property bool fresh: link === "live" && lastSnapshot !== null && totalProjects === 0 && projects.length === 0
  readonly property int totalNeeds: projects.reduce(function(acc, p) { return acc + p.needs.length }, 0)
  readonly property int totalRunning: projects.reduce(function(acc, p) { return acc + p.running.length }, 0)
  readonly property var queuedProjects: projects.filter(function(p) {
    return p.queue && ((p.queue.planned || 0) > 0 || (p.queue.merging || 0) > 0 || !!p.queue.stopped)
  })
  readonly property bool anyQueueStopped: queuedProjects.some(function(p) { return !!p.queue.stopped })

  readonly property bool hasSnapshot: lastSnapshot !== null && !fresh && (link === "live" || link === "lost")
  readonly property bool working: link === "live" && totalRunning > 0
  readonly property bool asking: link === "live" && totalNeeds > 0
  readonly property real iconDim: link !== "live" ? 0.4 : (working || asking) ? 1 : 0.5

  readonly property string effectiveSection: {
    if (section !== "") return section
    if (projects.length === 0 && !userCollapsedServer) return "server"
    return ""
  }

  readonly property string actionNote: {
    if (link === "old") return "This panel needs a newer Hyprlayer server."
    if (link === "refused") return "The Hyprlayer server refused this connection."
    if (link === "down") return "Hyprlayer cannot be reached right now."
    return ""
  }

  readonly property string actionLabel: {
    if (fresh) return "Add a project"
    if (link === "off") return "Start Hyprlayer"
    if (link === "old" || link === "refused" || link === "down") return "Open Hyprlayer"
    return ""
  }

  readonly property string heroMeta: {
    if (link === "loading") return "Connecting"
    if (link === "off") return "Not running"
    if (link === "old") return "Update needed"
    if (link === "refused") return "Access refused"
    if (link === "down") return "Unavailable"
    if (link === "lost") {
      var seenSec = Math.max(0, (nowMs - lastSnapshotAtMs) / 1000)
      return "Reconnecting · seen " + ageSeconds(seenSec) + " ago"
    }
    if (fresh) return "No projects yet"
    var parts = []
    if (totalNeeds > 0) parts.push(totalNeeds === 1 ? "1 needs you" : totalNeeds + " need you")
    if (totalRunning > 0) parts.push(totalRunning + " running")
    else parts.push(totalNeeds > 0 ? "Nothing running" : "Nothing running or waiting")
    return parts.join(" · ")
  }

  function serverHeaderNote(open) {
    var version = lastSnapshot && lastSnapshot.serverVersion ? "v" + lastSnapshot.serverVersion : ""
    if (open) {
      var upParts = []
      if (lastSnapshot && typeof lastSnapshot.startedAt === "number") {
        var upSec = Math.max(0, (serverNowMs() - lastSnapshot.startedAt) / 1000)
        upParts.push("Up " + ageSeconds(upSec))
      }
      if (version) upParts.push(version)
      return upParts.join(" · ")
    }
    if (hostStats) {
      var statParts = []
      if (typeof hostStats.cpuPercent === "number" && !isNaN(hostStats.cpuPercent)) {
        statParts.push("CPU " + Math.round(hostStats.cpuPercent) + "%")
      }
      if (typeof hostStats.memoryTotal === "number" && hostStats.memoryTotal > 0) {
        statParts.push("Memory " + Math.round(100 * hostStats.memoryUsed / hostStats.memoryTotal) + "%")
      }
      if (statParts.length > 0) return statParts.join(" · ")
    }
    return version
  }

  function projectGlyph(p) {
    if (p.headline && p.headline.kind === "need") return kindInfo(p.headline.needKind).glyph
    if (p.headline && p.headline.kind === "running") return "󰧞"
    if (p.needs.length > 0) return kindInfo(p.needs[0].kind).glyph
    if (p.running.length > 0) return "󰧞"
    return " "
  }

  function projectIsNeed(p) {
    if (p.headline) return p.headline.kind === "need"
    return p.needs.length > 0
  }

  function projectSub(p) {
    if (p.headline) {
      if (p.headline.kind === "need") {
        return kindInfo(p.headline.needKind).label + " · " + (p.headline.title || "")
      }
      if (p.headline.kind === "running") return p.headline.title || ""
      return p.headline.title || ""
    }
    if (p.needs.length > 0) {
      return kindInfo(p.needs[0].kind).label + " · " + p.needs[0].title
    }
    if (p.running.length > 0) return p.running[0].title
    return ""
  }

  function projectTrail(p) {
    if (projectIsNeed(p)) {
      var parts = []
      if (p.running.length > 0) parts.push(p.running.length + " running")
      var since = p.headline && p.headline.kind === "need" ? p.headline.since : (p.needs.length > 0 ? p.needs[0].since : null)
      var wait = ageMs(since)
      if (wait) parts.push(wait)
      return parts.join(" · ")
    }
    if (p.running.length > 0) return p.running.length + " running"
    return shortAgoMs(p.lastActiveAt)
  }

  readonly property var lines: {
    if (!hasSnapshot) return []
    var out = []
    var nextStop = 0
    function add(row) {
      var interactive = row.t !== "server" && !(row.t === "head" && !row.folds)
      row.stop = interactive ? nextStop++ : -2
      out.push(row)
    }

    var asks = projects.filter(function(p) { return p.needs.length > 0 }).length
    var cap = Math.max(6, Math.min(8, asks))
    var whole = effectiveSection === "projects"
    var chosen = projects.some(function(p) { return p.path === effectiveSection && (p.needs.length + p.running.length) > 1 })
    var n = whole || projects.length <= cap ? projects.length : cap
    if (effectiveSection === "queue" || (effectiveSection === "server" && projects.length > 0)) {
      n = 0
    }
    var projectsFolds = projects.length > 0 && (whole || n < projects.length)
    var projectsNote = !projects.length
      ? "None in 48 hours"
      : whole
        ? String(projects.length)
        : n === 0
          ? (totalNeeds > 0 ? (totalNeeds === 1 ? "1 needs you" : totalNeeds + " need you") : String(projects.length))
          : n < projects.length
            ? "All " + projects.length
            : ""

    add({
      t: "head",
      key: "projects",
      label: "Projects",
      open: whole,
      folds: projectsFolds,
      hot: n === 0 && totalNeeds > 0,
      note: projectsNote
    })

    projects.slice(0, n).forEach(function(p) {
      var open = p.path === effectiveSection
      add({ t: "project", e: p, open: open, bare: chosen })
      if (open) {
        p.needs.forEach(function(need) { add({ t: "agent", isNeed: true, e: need }) })
        p.running.forEach(function(run) { add({ t: "agent", isNeed: false, e: run }) })
      }
    })

    if (queuedProjects.length > 0) {
      var totals = { planned: 0, merging: 0 }
      queuedProjects.forEach(function(p) {
        totals.planned += p.queue.planned || 0
        totals.merging += p.queue.merging || 0
      })
      var queueOpen = effectiveSection === "queue"
      var qNote = queueText(totals)
      if (anyQueueStopped && !qNote) qNote = "Stopped"
      add({
        t: "head",
        key: "queue",
        label: "Queue",
        open: queueOpen,
        folds: true,
        hot: anyQueueStopped && !queueOpen,
        note: qNote
      })
      if (queueOpen) {
        queuedProjects.forEach(function(p) { add({ t: "queue", e: p }) })
      }
    }

    var serverOpen = effectiveSection === "server"
    add({
      t: "head",
      key: "server",
      label: "Server",
      open: serverOpen,
      folds: true,
      hot: false,
      note: serverHeaderNote(serverOpen)
    })
    if (serverOpen) {
      add({ t: "server" })
    }

    return out
  }

  readonly property int stops: lines.filter(function(r) { return r.stop >= 0 }).length

  function toggleSection(key) {
    if (key === "server") {
      if (effectiveSection === "server") {
        section = ""
        userCollapsedServer = true
      } else {
        section = "server"
        userCollapsedServer = false
      }
    } else if (key === "projects") {
      if (effectiveSection === "projects") {
        section = ""
      } else if (effectiveSection === "queue" || effectiveSection === "server") {
        section = ""
        userCollapsedServer = true
      } else {
        section = "projects"
      }
    } else {
      section = effectiveSection === key ? "" : key
      if (section !== "server") userCollapsedServer = true
    }
    if (cursor >= stops) cursor = stops - 1
  }

  function activateRow(row) {
    if (!row) return
    if (row.t === "head") {
      if (row.folds) toggleSection(row.key)
      return
    }
    if (row.t === "project") {
      var items = row.e.needs.length + row.e.running.length
      if (items > 1) {
        section = row.open ? "" : row.e.path
        if (cursor >= stops) cursor = stops - 1
      } else {
        openApp()
      }
      return
    }
    if (row.t === "agent" || row.t === "queue") {
      openApp()
    }
  }

  function rowAtStop(stopIdx) {
    for (var i = 0; i < lines.length; i++) {
      if (lines[i].stop === stopIdx) return lines[i]
    }
    return null
  }

  function moveCursor(dx, dy) {
    if (dx !== 0 && cursor >= 0) {
      var cur = rowAtStop(cursor)
      if (cur && cur.t === "project" && (cur.e.needs.length + cur.e.running.length) > 1) {
        if (dx > 0 && !cur.open) {
          section = cur.e.path
          return
        }
        if (dx < 0 && cur.open) {
          section = ""
          return
        }
      }
      if (cur && cur.t === "head" && cur.folds) {
        if (dx > 0 && !cur.open) {
          toggleSection(cur.key)
          return
        }
        if (dx < 0 && cur.open) {
          toggleSection(cur.key)
          return
        }
      }
      return
    }
    if (dy === 0 || stops <= 0) return
    if (cursor < 0) {
      cursor = dy > 0 ? 0 : stops - 1
    } else {
      cursor = clamp(cursor + dy, 0, stops - 1)
    }
  }

  function activateCursor() {
    if (!hasSnapshot && actionLabel !== "") {
      openApp()
      return
    }
    if (cursor < 0) return
    activateRow(rowAtStop(cursor))
  }

  // ---- bar button ---------------------------------------------------------
  BarIconButton {
    id: button
    anchors.horizontalCenter: root.vertical ? parent.horizontalCenter : undefined
    width: root.vertical ? root.barSize : implicitWidth
    height: root.vertical ? implicitHeight : root.height
    bar: root.bar
    tooltipText: root.heroMeta
    iconComponent: Component {
      Mark {
        size: 16
        tint: button.foreground
        topTint: root.asking ? root.urgent : tint
        topLift: root.asking ? 3 : 0
        dim: root.iconDim
      }
    }
    onPressed: root.toggle()
  }

  // ---- UI parts -----------------------------------------------------------
  component T: Text {
    textFormat: Text.PlainText
    color: root.foreground
    font.family: root.fontFamily
    font.pixelSize: Style.font.body
    elide: Text.ElideRight
  }

  component Dim: T {
    color: root.dim
    font.pixelSize: Style.font.caption
  }

  component Meter: Item {
    property real value: 0
    property bool alarming: false
    implicitHeight: Math.max(Style.space(4), Math.round(Style.spacing.controlHeight * 0.14))
    Rectangle {
      anchors.fill: parent
      radius: height / 2
      color: root.track
    }
    Rectangle {
      height: parent.height
      radius: height / 2
      width: parent.width * root.clamp(parent.value, 0, 1)
      color: parent.alarming ? root.urgent : root.foreground
    }
  }

  component Entry: Item {
    id: entry
    property int stop: -2
    property string glyph: ""
    property color glyphColor: root.dim
    property string title: ""
    property string sub: ""
    property string trail: ""
    property bool strong: false
    property string fold: ""
    property int subLines: 1
    property color trailColor: root.dim
    property color subColor: root.dim
    property bool muted: false
    signal activated()

    width: parent ? parent.width : 0
    implicitHeight: entryLines.implicitHeight + Style.space(8)

    CursorSurface {
      anchors.fill: parent
      anchors.leftMargin: -Style.space(8)
      anchors.rightMargin: -Style.space(8)
      hasCursor: entry.stop >= 0 && entry.stop === root.cursor
      foreground: root.foreground
    }

    T {
      id: mark
      visible: entry.glyph !== ""
      width: visible ? Style.space(24) : 0
      anchors.verticalCenter: parent.verticalCenter
      text: entry.glyph
      color: entry.glyphColor
      font.pixelSize: Style.font.icon
      elide: Text.ElideNone
    }

    Column {
      id: entryLines
      anchors.left: mark.right
      anchors.right: trailText.left
      anchors.rightMargin: Style.space(10)
      anchors.verticalCenter: parent.verticalCenter
      spacing: Style.space(1)

      T {
        id: titleText
        width: parent.width
        text: entry.title
        font.bold: entry.strong
        color: entry.muted ? root.dim : root.foreground
        wrapMode: Text.Wrap
        maximumLineCount: 2
      }
      Dim {
        width: parent.width
        text: entry.sub
        visible: text !== ""
        color: entry.subColor
        wrapMode: entry.subLines > 1 ? Text.Wrap : Text.NoWrap
        maximumLineCount: entry.subLines
      }
    }

    Dim {
      id: trailText
      anchors.right: foldMark.left
      anchors.rightMargin: foldMark.visible ? Style.space(6) : 0
      anchors.verticalCenter: parent.verticalCenter
      text: entry.trail
      color: entry.trailColor
      elide: Text.ElideNone
    }

    T {
      id: foldMark
      visible: entry.fold !== ""
      width: visible ? Math.ceil(implicitWidth) : 0
      anchors.right: parent.right
      anchors.verticalCenter: parent.verticalCenter
      text: entry.fold
      color: root.dim
      elide: Text.ElideNone
    }

    MouseArea {
      anchors.fill: parent
      hoverEnabled: true
      cursorShape: Qt.PointingHandCursor
      onEntered: if (entry.stop >= 0) root.cursor = entry.stop
      onClicked: entry.activated()
    }

    PanelToolTip {
      visible: entry.stop >= 0 && entry.stop === root.cursor && titleText.truncated
      text: entry.title
      fontFamily: root.fontFamily
    }
  }

  component Fold: Column {
    id: fold
    property var row
    property bool roomy: false
    signal activated()

    width: parent ? parent.width : 0

    Item {
      width: 1
      height: fold.roomy ? Style.space(8) : 0
    }
    PanelSeparator {
      foreground: root.foreground
    }
    Item {
      width: parent.width
      implicitHeight: fh.implicitHeight + Style.space(22)

      CursorSurface {
        anchors.fill: parent
        anchors.topMargin: Style.space(4)
        anchors.bottomMargin: Style.space(4)
        anchors.leftMargin: -Style.space(8)
        anchors.rightMargin: -Style.space(8)
        hasCursor: fold.row.folds && fold.row.stop >= 0 && fold.row.stop === root.cursor
        foreground: root.foreground
      }

      PanelSectionHeader {
        id: fh
        anchors.verticalCenter: parent.verticalCenter
        text: fold.row.label.toUpperCase()
        foreground: root.foreground
        fontFamily: root.fontFamily
      }

      Dim {
        anchors.right: chev.left
        anchors.rightMargin: chev.visible ? Style.space(6) : 0
        anchors.verticalCenter: parent.verticalCenter
        text: fold.row.note
        elide: Text.ElideNone
        color: fold.row.hot && !fold.row.open
          ? root.urgent
          : root.dim
      }

      T {
        id: chev
        visible: fold.row.folds
        width: visible ? Math.ceil(implicitWidth) : 0
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        text: fold.row.open ? "󰅀" : "󰅂"
        color: root.dim
        elide: Text.ElideNone
      }

      MouseArea {
        anchors.fill: parent
        enabled: fold.row.folds
        hoverEnabled: fold.row.folds
        cursorShape: fold.row.folds ? Qt.PointingHandCursor : Qt.ArrowCursor
        onEntered: if (fold.row.stop >= 0) root.cursor = fold.row.stop
        onClicked: fold.activated()
      }
    }
  }

  component ServerBlock: Column {
    id: sb
    width: parent ? parent.width : 0
    spacing: Style.space(8)

    readonly property var meters: {
      if (!root.hostStats) return []
      var out = []
      if (typeof root.hostStats.cpuPercent === "number" && !isNaN(root.hostStats.cpuPercent)) {
        out.push({
          l: "CPU",
          v: root.hostStats.cpuPercent / 100,
          t: Math.round(root.hostStats.cpuPercent) + "%"
        })
      }
      if (typeof root.hostStats.memoryTotal === "number" && root.hostStats.memoryTotal > 0) {
        out.push({
          l: "Memory",
          v: root.hostStats.memoryUsed / root.hostStats.memoryTotal,
          t: root.formatGiB(root.hostStats.memoryUsed) + " / " + root.formatGiB(root.hostStats.memoryTotal) + " GB"
        })
      }
      return out
    }

    Dim {
      visible: !root.hostStats
      text: "Reading host stats…"
    }

    Repeater {
      model: sb.meters
      Item {
        required property var modelData
        width: sb.width
        implicitHeight: labelText.implicitHeight
        T {
          id: labelText
          text: modelData.l
          font.pixelSize: Style.font.bodySmall
          width: Style.space(64)
        }
        Meter {
          anchors.left: labelText.right
          anchors.right: valueText.left
          anchors.rightMargin: Style.space(12)
          anchors.verticalCenter: parent.verticalCenter
          value: modelData.v
          alarming: modelData.v > 0.9
        }
        T {
          id: valueText
          anchors.right: parent.right
          text: modelData.t
          width: Style.space(92)
          horizontalAlignment: Text.AlignRight
          font.pixelSize: Style.font.bodySmall
        }
      }
    }

    Item {
      visible: !!(root.hostStats && root.hostStats.load && root.hostStats.load.length > 0)
      width: parent.width
      implicitHeight: loadLabel.implicitHeight
      T {
        id: loadLabel
        text: "Load"
        font.pixelSize: Style.font.bodySmall
      }
      T {
        anchors.right: parent.right
        text: visible
          ? Commons.I18n.formatNumber(root.hostStats.load[0], 1) + " on " + root.hostStats.cpus + " cores"
          : ""
        font.pixelSize: Style.font.bodySmall
      }
    }
  }

  component Action: Item {
    id: action
    property string text
    property string label
    signal triggered()
    width: parent ? parent.width : 0
    implicitHeight: actionCol.implicitHeight
    Column {
      id: actionCol
      width: parent.width
      spacing: Style.space(12)
      T {
        width: parent.width
        text: action.text
        wrapMode: Text.WordWrap
        elide: Text.ElideNone
        visible: text !== ""
      }
      Button {
        visible: action.label !== ""
        text: action.label
        foreground: root.foreground
        fontFamily: root.fontFamily
        bordered: true
        onClicked: action.triggered()
      }
    }
  }

  // ---- panel --------------------------------------------------------------
  KeyboardPanel {
    id: panel
    anchorItem: button
    owner: root
    bar: root.bar
    open: root.opened
    focusTarget: panel.loadedContent
    contentWidth: panel.fittedContentWidth(Style.space(400))
    contentHeight: panel.fittedContentHeight(panel.loadedContentHeight, Style.space(600))

    content: PanelKeyCatcher {
      implicitHeight: column.implicitHeight
      anchors.fill: parent
      onMoveRequested: function(dx, dy) { root.moveCursor(dx, dy) }
      onActivateRequested: root.activateCursor()
      onCloseRequested: root.close()
      onTabRequested: function(direction) { root.switchPanel(direction) }

      Flickable {
        id: flick
        anchors.fill: parent
        anchors.leftMargin: -Style.space(10)
        anchors.rightMargin: -Style.space(10)
        contentWidth: width
        contentHeight: column.implicitHeight
        clip: true
        interactive: contentHeight > height
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

        Column {
          id: column
          x: Style.space(10)
          width: flick.width - Style.space(20)
          spacing: Style.space(14)

          PanelHero {
            width: parent.width
            title: "Hyprlayer"
            meta: root.heroMeta
            foreground: root.foreground
            fontFamily: root.fontFamily
            iconComponent: Component {
              Mark {
                size: Style.font.display
                tint: root.foreground
                dim: root.link === "live" ? 1 : 0.5
              }
            }
            trailingControl: Component {
              HeroButton {
                visible: root.actionLabel === ""
                glyph: "󰏌"
                tooltip: "Open Hyprlayer"
                fontFamily: root.fontFamily
                onClicked: root.openApp()
              }
            }
          }

          Loader {
            active: root.actionLabel !== "" || root.actionNote !== ""
            visible: active
            width: parent.width
            sourceComponent: Column {
              spacing: Style.space(14)
              PanelSeparator { foreground: root.foreground }
              Action {
                text: root.actionNote
                label: root.actionLabel
                onTriggered: root.openApp()
              }
            }
          }

          Loader {
            active: root.hasSnapshot
            visible: active
            width: parent.width
            opacity: root.link === "lost" ? 0.7 : 1
            sourceComponent: Column {
              Repeater {
                id: rowsRepeater
                model: root.lines
                Loader {
                  id: cell
                  required property var modelData
                  required property int index
                  width: parent.width
                  sourceComponent: modelData.t === "head"
                    ? foldRow
                    : modelData.t === "server"
                      ? serverRow
                      : modelData.t === "project"
                        ? projectRow
                        : modelData.t === "agent"
                          ? agentRow
                          : queueRow

                  Connections {
                    target: root
                    function onCursorChanged() {
                      if (cell.modelData.stop >= 0 && cell.modelData.stop === root.cursor && flick.contentHeight > flick.height) {
                        var pos = cell.mapToItem(column, 0, 0).y
                        if (pos < flick.contentY) {
                          flick.contentY = Math.max(0, pos - Style.space(8))
                        } else if (pos + cell.height > flick.contentY + flick.height) {
                          flick.contentY = Math.min(flick.contentHeight - flick.height, pos + cell.height - flick.height + Style.space(8))
                        }
                      }
                    }
                  }

                  Component {
                    id: foldRow
                    Fold {
                      row: cell.modelData
                      roomy: cell.index > 0 && root.lines[cell.index - 1].t !== "head" && root.lines[cell.index - 1].t !== "server"
                      onActivated: root.activateRow(cell.modelData)
                    }
                  }

                  Component {
                    id: serverRow
                    Column {
                      bottomPadding: Style.space(10)
                      ServerBlock { }
                    }
                  }

                  Component {
                    id: projectRow
                    Column {
                      id: pr
                      readonly property var p: cell.modelData.e
                      readonly property bool asks: root.projectIsNeed(p)
                      readonly property int items: p.needs.length + p.running.length
                      bottomPadding: Style.space(3)
                      Entry {
                        stop: cell.modelData.stop
                        strong: pr.asks
                        title: pr.p.name
                        glyph: root.projectGlyph(pr.p)
                        glyphColor: pr.asks ? root.urgent : root.dim
                        sub: cell.modelData.bare ? "" : root.projectSub(pr.p)
                        subLines: 2
                        subColor: pr.asks ? root.foreground : root.dim
                        trail: root.projectTrail(pr.p)
                        fold: cell.modelData.open ? "󰅀" : pr.items > 1 ? "󰅂" : ""
                        onActivated: root.activateRow(cell.modelData)
                      }
                    }
                  }

                  Component {
                    id: agentRow
                    Column {
                      id: ag
                      readonly property var e: cell.modelData.e
                      readonly property bool isNeed: cell.modelData.isNeed
                      leftPadding: Style.space(24)
                      bottomPadding: Style.space(3)
                      Entry {
                        width: ag.width - Style.space(24)
                        stop: cell.modelData.stop
                        strong: ag.isNeed
                        glyph: ag.isNeed ? root.kindInfo(ag.e.kind).glyph : " "
                        glyphColor: root.urgent
                        title: ag.e.title || ""
                        sub: ag.isNeed ? root.kindInfo(ag.e.kind).label : ag.e.lead ? "" : root.stageLabel(ag.e.stage)
                        trail: root.ageMs(ag.e.since)
                        onActivated: root.activateRow(cell.modelData)
                      }
                    }
                  }

                  Component {
                    id: queueRow
                    Column {
                      readonly property var p: cell.modelData.e
                      readonly property bool stopped: !!(p.queue && (p.queue.stopped || (p.queue.front && p.queue.front.state === "stopped")))
                      bottomPadding: Style.space(3)
                      Entry {
                        stop: cell.modelData.stop
                        title: parent.p.name
                        sub: root.queueFrontText(parent.p.queue.front)
                        subLines: 2
                        subColor: parent.stopped ? root.urgent : root.dim
                        trail: root.queueText(parent.p.queue)
                        onActivated: root.activateRow(cell.modelData)
                      }
                    }
                  }
                }
              }
            }
          }
        }
      }
    }
  }
}
