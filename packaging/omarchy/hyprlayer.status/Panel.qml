import QtQuick
import QtQuick.Controls
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "Store.js" as Store

Panel {
  id: root
  ipcTarget: "hyprlayer.status"
  manageIpc: false

  readonly property string binary: String(setting("binary", "hyprlayer-desktop") || "hyprlayer-desktop")
  readonly property string appCommand: String(setting("appCommand", "hyprlayer-desktop") || "hyprlayer-desktop")

  property var feed: null
  property int panelId: 0

  visible: !!(feed && feed.binaryAvailable)
  implicitWidth: visible ? (vertical ? barSize : button.implicitWidth) : 0
  implicitHeight: visible ? button.implicitHeight : 0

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

  readonly property string link: feed ? feed.link : "loading"
  readonly property var lastSnapshot: feed ? feed.lastSnapshot : null
  readonly property var statsByServer: feed ? feed.statsByServer : ({})
  readonly property real clockOffsetMs: feed ? feed.clockOffsetMs : 0
  readonly property real lastSnapshotAtMs: feed ? feed.lastSnapshotAtMs : 0
  readonly property real nowMs: feed ? feed.nowMs : Date.now()

  property string section: ""
  property bool userCollapsedServer: false
  property int cursor: -1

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

  function serverStateLabel(state) {
    if (state === "offline") return "Offline"
    if (state === "signIn") return "Sign in"
    if (state === "updateNeeded") return "Update needed"
    if (state === "notRunning") return "Not running"
    if (state === "refused") return "Access refused"
    if (state === "connecting") return "Connecting"
    return ""
  }

  function serverStateActionable(state) {
    return state === "signIn" || state === "updateNeeded" || state === "notRunning" || state === "refused"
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

  function projectKey(p) {
    return (p.serverId || "local") + "\u0000" + (p.path || "")
  }

  function projectTitle(p) {
    if (p.showServer && p.serverName) {
      return p.name + " on " + p.serverName
    }
    return p.name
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

  function openApp() {
    if (!appCommand) return
    Quickshell.execDetached([appCommand])
    root.close()
  }

  onOpenedChanged: {
    if (opened) {
      cursor = -1
    }
    if (feed && panelId > 0) {
      feed.setPanelOpen(panelId, opened)
    }
  }

  onLastSnapshotChanged: {
    if (!lastSnapshot) return
    if (section && section !== "projects" && section !== "queue" && section !== "server") {
      var expandable = (lastSnapshot.projects || []).some(function(p) {
        var items = (Array.isArray(p.needs) ? p.needs.length : 0) + (Array.isArray(p.running) ? p.running.length : 0)
        return root.projectKey(p) === section && items > 1
      })
      if (!expandable) section = ""
    }
    if (cursor >= stops) cursor = stops - 1
  }

  Component.onCompleted: {
    var handle = Store.acquire(Qt.resolvedUrl("FeedService.qml"), root.binary)
    panelId = handle.id
    feed = handle.service
    if (feed && opened) {
      feed.setPanelOpen(panelId, true)
    }
  }

  Component.onDestruction: {
    if (panelId > 0) {
      Store.release(panelId)
      panelId = 0
    }
    feed = null
  }

  // ---- snapshot projection ------------------------------------------------
  readonly property var servers: {
    if (!lastSnapshot || !Array.isArray(lastSnapshot.servers)) return []
    return lastSnapshot.servers
  }
  readonly property bool manyServers: servers.length > 1
  readonly property var connectedServers: servers.filter(function(s) { return s.state === "connected" })
  readonly property bool anyServerConnected: !manyServers ? (link === "live") : (connectedServers.length > 0)
  readonly property var singleHostStats: {
    if (statsByServer["local"]) return statsByServer["local"]
    if (servers.length === 1 && statsByServer[servers[0].id]) return statsByServer[servers[0].id]
    return null
  }

  readonly property var projects: {
    if (!lastSnapshot || !Array.isArray(lastSnapshot.projects)) return []
    return lastSnapshot.projects.map(function(p) {
      return {
        serverId: p.serverId || "local",
        serverName: p.serverName || "",
        showServer: !!p.showServer,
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

  readonly property var rollup: lastSnapshot && lastSnapshot.rollup ? lastSnapshot.rollup : null
  readonly property int totalProjects: lastSnapshot && typeof lastSnapshot.totalProjects === "number"
    ? lastSnapshot.totalProjects
    : projects.length
  readonly property bool fresh: !manyServers && link === "live" && lastSnapshot !== null && totalProjects === 0 && projects.length === 0
  readonly property int totalNeeds: rollup && typeof rollup.needs === "number"
    ? rollup.needs
    : projects.reduce(function(acc, p) { return acc + p.needs.length }, 0)
  readonly property int totalRunning: rollup && typeof rollup.running === "number"
    ? rollup.running
    : projects.reduce(function(acc, p) { return acc + p.running.length }, 0)
  readonly property int collapsedProjects: rollup && typeof rollup.collapsedProjects === "number"
    ? rollup.collapsedProjects
    : Math.min(projects.length, Math.max(6, Math.min(8, projects.filter(function(p) { return p.needs.length > 0 }).length)))
  readonly property var queuedProjects: projects.filter(function(p) {
    return p.queue && ((p.queue.planned || 0) > 0 || (p.queue.merging || 0) > 0 || !!p.queue.stopped)
  })
  readonly property bool anyQueueStopped: rollup && typeof rollup.queueStopped === "boolean"
    ? rollup.queueStopped
    : queuedProjects.some(function(p) { return !!p.queue.stopped })

  readonly property bool hasSnapshot: lastSnapshot !== null && !fresh && (link === "live" || link === "lost")
  readonly property bool working: link === "live" && totalRunning > 0
  readonly property bool asking: link === "live" && totalNeeds > 0
  readonly property real iconDim: !anyServerConnected ? 0.4 : (working || asking) ? 1 : 0.5

  readonly property string effectiveSection: {
    if (section !== "") return section
    if (projects.length === 0 && !userCollapsedServer) return "server"
    return ""
  }

  readonly property string actionNote: {
    if (manyServers) return ""
    if (link === "old") return "This panel needs a newer Hyprlayer server."
    if (link === "refused") return "The Hyprlayer server refused this connection."
    if (link === "down") return "Hyprlayer cannot be reached right now."
    return ""
  }

  readonly property string actionLabel: {
    if (manyServers) return ""
    if (fresh) return "Add a project"
    if (link === "off") return "Start Hyprlayer"
    if (link === "old" || link === "refused" || link === "down") return "Open Hyprlayer"
    return ""
  }

  readonly property string heroMeta: {
    if (link === "loading") return "Connecting"
    if (!manyServers) {
      if (link === "off") return "Not running"
      if (link === "old") return "Update needed"
      if (link === "refused") return "Access refused"
      if (link === "down") return "Unavailable"
    }
    if (link === "lost") {
      var seenSec = Math.max(0, (nowMs - lastSnapshotAtMs) / 1000)
      return "Reconnecting · seen " + ageSeconds(seenSec) + " ago"
    }
    if (manyServers && connectedServers.length === 0) {
      var allConnecting = servers.every(function(s) { return s.state === "connecting" })
      return allConnecting ? "Connecting" : "No servers connected"
    }
    if (fresh) return "No projects yet"
    var parts = []
    if (totalNeeds > 0) parts.push(totalNeeds === 1 ? "1 needs you" : totalNeeds + " need you")
    if (totalRunning > 0) parts.push(totalRunning + " running")
    else parts.push(totalNeeds > 0 ? "Nothing running" : "Nothing running or waiting")
    return parts.join(" · ")
  }

  function serverHeaderNote(open) {
    if (manyServers) {
      if (open) return String(servers.length)
      var bad = servers.filter(function(s) { return s.state !== "connected" })
      if (bad.length > 1) return bad.length + " of " + servers.length + " not connected"
      if (bad.length === 1) return bad[0].name + ": " + serverStateLabel(bad[0].state).toLowerCase()
      return servers.length + " connected"
    }
    var version = lastSnapshot && lastSnapshot.serverVersion ? "v" + lastSnapshot.serverVersion : ""
    if (open) {
      var upParts = []
      if (lastSnapshot && typeof lastSnapshot.startedAt === "number" && lastSnapshot.startedAt > 0) {
        var upSec = Math.max(0, (serverNowMs() - lastSnapshot.startedAt) / 1000)
        upParts.push("Up " + ageSeconds(upSec))
      }
      if (version) upParts.push(version)
      return upParts.join(" · ")
    }
    if (singleHostStats) {
      var statParts = []
      if (typeof singleHostStats.cpuPercent === "number" && !isNaN(singleHostStats.cpuPercent)) {
        statParts.push("CPU " + Math.round(singleHostStats.cpuPercent) + "%")
      }
      if (typeof singleHostStats.memoryTotal === "number" && singleHostStats.memoryTotal > 0) {
        statParts.push("Memory " + Math.round(100 * singleHostStats.memoryUsed / singleHostStats.memoryTotal) + "%")
      }
      if (statParts.length > 0) return statParts.join(" · ")
    }
    return version
  }

  function serverRowTrail(s) {
    if (!s) return ""
    if (s.state !== "connected") return serverStateLabel(s.state)
    var st = statsByServer[s.id]
    if (st) {
      var parts = []
      if (typeof st.cpuPercent === "number" && !isNaN(st.cpuPercent)) {
        parts.push("CPU " + Math.round(st.cpuPercent) + "%")
      }
      if (typeof st.memoryTotal === "number" && st.memoryTotal > 0) {
        parts.push("Memory " + Math.round(100 * st.memoryUsed / st.memoryTotal) + "%")
      }
      if (st.load && st.load.length > 0 && typeof st.load[0] === "number") {
        parts.push("Load " + Commons.I18n.formatNumber(st.load[0], 1))
      }
      if (parts.length > 0) return parts.join(" · ")
    }
    return s.version ? "v" + s.version : "Connected"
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

    var whole = effectiveSection === "projects"
    var chosen = projects.some(function(p) { return root.projectKey(p) === effectiveSection && (p.needs.length + p.running.length) > 1 })
    var n = whole ? projects.length : collapsedProjects
    if (effectiveSection === "queue" || (effectiveSection === "server" && projects.length > 0)) {
      n = 0
    }
    var projectsFolds = projects.length > 0 && (whole || n < projects.length)
    var projectsNote = !projects.length
      ? (manyServers && connectedServers.length === 0 ? "None connected" : "None in 48 hours")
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
      var key = root.projectKey(p)
      var open = key === effectiveSection
      add({ t: "project", e: p, key: key, open: open, bare: chosen })
      if (open) {
        p.needs.forEach(function(need) { add({ t: "agent", isNeed: true, e: need }) })
        p.running.forEach(function(run) { add({ t: "agent", isNeed: false, e: run }) })
      }
    })

    if (queuedProjects.length > 0) {
      var totals = rollup
        ? { planned: rollup.planned || 0, merging: rollup.merging || 0 }
        : {
            planned: queuedProjects.reduce(function(a, p) { return a + (p.queue.planned || 0) }, 0),
            merging: queuedProjects.reduce(function(a, p) { return a + (p.queue.merging || 0) }, 0)
          }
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
      label: manyServers ? "Servers" : "Server",
      open: serverOpen,
      folds: true,
      hot: false,
      note: serverHeaderNote(serverOpen)
    })
    if (serverOpen) {
      if (manyServers) {
        servers.forEach(function(s) { add({ t: "host", e: s }) })
      } else {
        add({ t: "server" })
      }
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
        section = row.open ? "" : row.key
        if (cursor >= stops) cursor = stops - 1
      } else {
        openApp()
      }
      return
    }
    if (row.t === "agent" || row.t === "queue" || row.t === "host") {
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
          section = cur.key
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
    visible: root.visible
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
        anchors.left: fh.right
        anchors.leftMargin: Style.space(12)
        anchors.right: chev.left
        anchors.rightMargin: chev.visible ? Style.space(6) : 0
        anchors.verticalCenter: parent.verticalCenter
        horizontalAlignment: Text.AlignRight
        text: fold.row.note
        elide: Text.ElideRight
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
      if (!root.singleHostStats) return []
      var out = []
      if (typeof root.singleHostStats.cpuPercent === "number" && !isNaN(root.singleHostStats.cpuPercent)) {
        out.push({
          l: "CPU",
          v: root.singleHostStats.cpuPercent / 100,
          t: Math.round(root.singleHostStats.cpuPercent) + "%"
        })
      }
      if (typeof root.singleHostStats.memoryTotal === "number" && root.singleHostStats.memoryTotal > 0) {
        out.push({
          l: "Memory",
          v: root.singleHostStats.memoryUsed / root.singleHostStats.memoryTotal,
          t: root.formatGiB(root.singleHostStats.memoryUsed) + " / " + root.formatGiB(root.singleHostStats.memoryTotal) + " GB"
        })
      }
      return out
    }

    Dim {
      visible: !root.singleHostStats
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
      visible: !!(root.singleHostStats && root.singleHostStats.load && root.singleHostStats.load.length > 0)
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
          ? Commons.I18n.formatNumber(root.singleHostStats.load[0], 1) + " on " + root.singleHostStats.cpus + " cores"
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
                dim: root.anyServerConnected ? 1 : 0.5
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
                      : modelData.t === "host"
                        ? hostRow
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
                    id: hostRow
                    Column {
                      readonly property var s: cell.modelData.e
                      bottomPadding: Style.space(3)
                      Entry {
                        stop: cell.modelData.stop
                        title: parent.s.name
                        trail: root.serverRowTrail(parent.s)
                        trailColor: root.serverStateActionable(parent.s.state) ? root.foreground : root.dim
                        onActivated: root.activateRow(cell.modelData)
                      }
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
                        title: root.projectTitle(pr.p)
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
                        title: root.projectTitle(parent.p)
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
