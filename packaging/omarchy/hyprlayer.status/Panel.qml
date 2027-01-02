import QtQuick
import QtQuick.Controls
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Commons as Commons
import qs.Ui
import "." as Local

Panel {
  id: root
  ipcTarget: "hyprlayer.status"
  manageIpc: false

  readonly property string binary: String(setting("binary", "hyprlayer-desktop") || "hyprlayer-desktop")
  readonly property string appCommand: String(setting("appCommand", "hyprlayer-desktop") || "hyprlayer-desktop")

  readonly property var feed: Local.FeedService
  property int panelId: 0

  visible: !!(feed && feed.binaryAvailable)
  implicitWidth: visible ? (vertical ? barSize : button.implicitWidth) : 0
  implicitHeight: visible ? button.implicitHeight : 0

  readonly property bool vertical: bar ? bar.vertical : false
  readonly property int barSize: bar ? bar.barSize : Style.bar.sizeHorizontal
  readonly property color foreground: Commons.Color.popups.text
  readonly property color urgent: bar ? bar.urgent : Commons.Color.urgent
  readonly property color accent: Commons.Color.accent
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

  readonly property var glyphs: ({
    question:      "󰘥",
    permission:    "󰌾",
    goalWaiting:   "󰘥",
    goalPaused:    "󰏥",
    mergeOk:       "󰘬",
    mergeStopped:  "󰏥",
    mergeFailed:   "󰅙",
    mergeConflict: "󰘭",
    sessionFailed: "󰀪"
  })

  function glyphFor(kind) {
    return glyphs[kind] || "󰀨"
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

  function ageMs(sinceMs) {
    if (sinceMs === undefined || sinceMs === null || isNaN(sinceMs)) return ""
    return ageSeconds(Math.max(0, (nowMs - clockOffsetMs - sinceMs) / 1000))
  }

  function shortAgoMs(tsMs) {
    var a = ageMs(tsMs)
    return a ? a.split(" ")[0] + " ago" : ""
  }

  function openApp() {
    if (!appCommand) return
    Quickshell.execDetached([appCommand])
    root.close()
  }

  function openTarget(clickTarget) {
    if (!appCommand) return
    if (clickTarget && typeof clickTarget === "object") {
      Quickshell.execDetached([appCommand, "--open", JSON.stringify(clickTarget)])
      root.close()
      return
    }
    openApp()
  }

  onBinaryChanged: {
    if (panelId > 0) Local.FeedService.setBinary(root.binary)
  }

  onOpenedChanged: {
    if (opened) cursor = -1
    if (feed && panelId > 0) feed.setPanelOpen(panelId, opened)
  }

  onLastSnapshotChanged: {
    if (!lastSnapshot) return
    if ((section === "needs" && needs.length === 0)
        || (section === "running" && running.length === 0)
        || (section === "ready" && ready.length === 0)
        || (section === "queue" && queuedProjects.length === 0)) {
      section = ""
    }
    if (cursor >= stops) cursor = stops - 1
  }

  Component.onCompleted: {
    panelId = Local.FeedService.attach(root.binary)
    if (opened) Local.FeedService.setPanelOpen(panelId, true)
  }

  Component.onDestruction: {
    if (panelId > 0) {
      Local.FeedService.detach(panelId)
      panelId = 0
    }
  }

  // ---- bindings straight from Rust feed -----------------------------------
  readonly property var servers: lastSnapshot && Array.isArray(lastSnapshot.servers) ? lastSnapshot.servers : []
  readonly property var projects: lastSnapshot && Array.isArray(lastSnapshot.projects) ? lastSnapshot.projects : []
  readonly property var needs: lastSnapshot && Array.isArray(lastSnapshot.needs) ? lastSnapshot.needs : []
  readonly property var running: lastSnapshot && Array.isArray(lastSnapshot.running) ? lastSnapshot.running : []
  readonly property var ready: lastSnapshot && Array.isArray(lastSnapshot.ready) ? lastSnapshot.ready : []
  readonly property var rollup: lastSnapshot && lastSnapshot.rollup ? lastSnapshot.rollup : null
  readonly property bool manyServers: servers.length > 1
  readonly property bool anyServerConnected: manyServers
    ? !!(rollup && rollup.anyServerConnected)
    : link === "live"
  readonly property var singleStats: statsByServer["local"]
    || (servers.length === 1 ? statsByServer[servers[0].id] : null)
    || null
  readonly property var singleDisplay: singleStats && singleStats.display ? singleStats.display : null

  readonly property int totalProjects: lastSnapshot && typeof lastSnapshot.totalProjects === "number"
    ? lastSnapshot.totalProjects : 0
  readonly property bool fresh: !manyServers && link === "live" && lastSnapshot !== null
    && totalProjects === 0 && projects.length === 0
  readonly property int totalNeeds: rollup ? rollup.needs : needs.length
  readonly property int totalRunning: rollup ? rollup.running : running.length
  readonly property int totalReady: rollup ? rollup.ready : ready.length
  readonly property int collapsedNeeds: rollup ? rollup.collapsedNeeds : needs.length
  readonly property int collapsedRunning: rollup ? rollup.collapsedRunning : running.length
  readonly property int collapsedReady: rollup ? rollup.collapsedReady : ready.length
  readonly property var queuedProjects: projects.filter(function(p) { return !!(p.queue && p.queue.active) })
  readonly property bool anyQueueStopped: !!(rollup && rollup.queueStopped)

  readonly property bool hasSnapshot: lastSnapshot !== null && !fresh && (link === "live" || link === "lost")
  readonly property bool working: link === "live" && totalRunning > 0
  readonly property bool asking: link === "live" && totalNeeds > 0
  readonly property real iconDim: !anyServerConnected ? 0.4 : (working || asking) ? 1 : 0.5

  readonly property string effectiveSection: {
    if (section !== "") return section
    if (needs.length === 0 && running.length === 0 && ready.length === 0 && !userCollapsedServer) return "server"
    return ""
  }

  readonly property string actionNote: manyServers ? ""
    : link === "old" ? "This panel needs a newer Hyprlayer server."
    : link === "refused" ? "The Hyprlayer server refused this connection."
    : link === "down" ? "Hyprlayer cannot be reached right now."
    : ""

  readonly property string actionLabel: manyServers ? ""
    : fresh ? "Add a project"
    : link === "off" ? "Start Hyprlayer"
    : (link === "old" || link === "refused" || link === "down") ? "Open Hyprlayer"
    : ""

  readonly property string heroMeta: {
    if (link === "loading") return "Connecting"
    if (link === "lost") return "Reconnecting · seen " + ageSeconds(Math.max(0, (nowMs - lastSnapshotAtMs) / 1000)) + " ago"
    if (!manyServers) {
      if (link === "off") return "Not running"
      if (link === "old") return "Update needed"
      if (link === "refused") return "Access refused"
      if (link === "down") return "Unavailable"
    }
    return rollup ? rollup.heroMeta : ""
  }

  readonly property string singleServerOpenNote: {
    var version = lastSnapshot && lastSnapshot.serverVersion ? "v" + lastSnapshot.serverVersion : ""
    var up = lastSnapshot && typeof lastSnapshot.startedAt === "number" && lastSnapshot.startedAt > 0
      ? "Up " + ageSeconds(Math.max(0, (nowMs - clockOffsetMs - lastSnapshot.startedAt) / 1000))
      : ""
    return up && version ? up + " · " + version : (up || version)
  }

  readonly property var layoutSlices: {
    var top = []
    var mid = []
    var bottom = []
    if (!hasSnapshot) return { top: top, mid: mid, bottom: bottom, all: [], stops: 0 }

    var expanded = effectiveSection !== ""
    var seenExpanded = false
    var nextStop = 0

    function pushRow(row, inMid) {
      var interactive = row.t !== "server" && !(row.t === "head" && !row.folds)
      row.stop = interactive ? nextStop++ : -2
      if (!expanded || !inMid) {
        if (expanded && seenExpanded) bottom.push(row)
        else top.push(row)
      } else {
        mid.push(row)
      }
    }

    function addFeedSection(key, label, items, cap, collapsedNote, hiddenNote, hotLabel, hotNote, itemType) {
      if (items.length === 0) return
      var isOpen = effectiveSection === key
      var hidden = expanded && !isOpen
      var count = isOpen ? items.length : (hidden ? 0 : cap)
      var folds = isOpen || hidden || items.length > cap
      var note = isOpen
        ? String(items.length)
        : hidden
          ? hiddenNote
          : collapsedNote
      pushRow({
        t: "head",
        key: key,
        label: label,
        open: isOpen,
        folds: folds,
        hotLabel: hotLabel && !hidden,
        hot: hotNote,
        note: note
      }, false)
      if (isOpen) seenExpanded = true
      for (var i = 0; i < count; i++) {
        pushRow({ t: itemType, e: items[i] }, isOpen)
      }
    }

    addFeedSection(
      "needs",
      "Needs you",
      needs,
      collapsedNeeds,
      rollup ? rollup.needsCollapsedNote : String(needs.length),
      rollup ? rollup.needsHiddenNote : String(needs.length),
      true,
      true,
      "need"
    )
    addFeedSection(
      "running",
      "Running",
      running,
      collapsedRunning,
      rollup ? rollup.runningCollapsedNote : String(running.length),
      rollup ? rollup.runningHiddenNote : String(running.length),
      false,
      false,
      "run"
    )
    addFeedSection(
      "ready",
      "Ready to review",
      ready,
      collapsedReady,
      rollup ? rollup.readyCollapsedNote : String(ready.length),
      rollup ? rollup.readyHiddenNote : String(ready.length),
      false,
      false,
      "ready"
    )

    if (queuedProjects.length > 0) {
      var queueOpen = effectiveSection === "queue"
      pushRow({
        t: "head",
        key: "queue",
        label: "Queue",
        open: queueOpen,
        folds: true,
        hotLabel: false,
        hot: anyQueueStopped && !queueOpen,
        note: rollup ? rollup.queueSummary : ""
      }, false)
      if (queueOpen) {
        seenExpanded = true
        for (var q = 0; q < queuedProjects.length; q++) {
          pushRow({ t: "queue", e: queuedProjects[q] }, true)
        }
      }
    }

    var serverOpen = effectiveSection === "server"
    var srvNote = manyServers
      ? (serverOpen ? String(servers.length) : (rollup ? rollup.serversSummary : ""))
      : (serverOpen ? singleServerOpenNote : (singleDisplay && singleDisplay.headerSummary ? singleDisplay.headerSummary : (lastSnapshot && lastSnapshot.serverVersion ? "v" + lastSnapshot.serverVersion : "")))
    pushRow({
      t: "head",
      key: "server",
      label: manyServers ? "Servers" : "Server",
      open: serverOpen,
      folds: true,
      hotLabel: false,
      hot: manyServers && !!(rollup && rollup.serversAttention),
      note: srvNote
    }, false)
    if (serverOpen) {
      seenExpanded = true
      if (manyServers) {
        for (var s = 0; s < servers.length; s++) {
          pushRow({ t: "host", e: servers[s] }, true)
        }
      } else {
        pushRow({ t: "server" }, true)
      }
    }

    return { top: top, mid: mid, bottom: bottom, all: top.concat(mid, bottom), stops: nextStop }
  }

  readonly property var lines: layoutSlices.all
  readonly property int stops: layoutSlices.stops

  function toggleSection(key) {
    if (key === "server") {
      if (effectiveSection === "server") {
        section = ""
        userCollapsedServer = true
      } else {
        section = "server"
        userCollapsedServer = false
      }
    } else if (effectiveSection === key) {
      section = ""
      userCollapsedServer = true
    } else {
      section = key
      userCollapsedServer = true
    }
    if (cursor >= stops) cursor = stops - 1
  }

  function activateRow(row) {
    if (!row) return
    if (row.t === "head") {
      if (row.folds) toggleSection(row.key)
      return
    }
    if (row.t === "need" || row.t === "run" || row.t === "ready" || row.t === "host") {
      openTarget(row.e ? row.e.clickTarget : null)
      return
    }
    if (row.t === "queue") {
      openTarget(row.e && row.e.queue ? row.e.queue.clickTarget : null)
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
      if (cur && cur.t === "head" && cur.folds) {
        if ((dx > 0 && !cur.open) || (dx < 0 && cur.open)) toggleSection(cur.key)
      }
      return
    }
    if (dy === 0 || stops <= 0) return
    cursor = cursor < 0
      ? (dy > 0 ? 0 : stops - 1)
      : Math.max(0, Math.min(stops - 1, cursor + dy))
  }

  function activateCursor() {
    if (!hasSnapshot && actionLabel !== "") {
      openApp()
      return
    }
    if (cursor >= 0) activateRow(rowAtStop(cursor))
  }

  // ---- bar button ---------------------------------------------------------
  WidgetButton {
    id: button
    visible: root.visible
    anchors.horizontalCenter: root.vertical ? parent.horizontalCenter : undefined
    width: root.vertical ? root.barSize : implicitWidth
    height: root.vertical ? implicitHeight : root.height
    bar: root.bar
    tooltipText: root.heroMeta
    labelVisible: false
    hasVisualContent: true
    fixedWidth: vertical ? -1 : Style.bar.iconSlot
    fixedHeight: vertical ? Style.bar.iconSlot : -1
    onPressed: root.toggle()

    Mark {
      x: (parent.width - width) / 2
      y: (parent.height - height) / 2
      scale: button.pressScale
      paintedHeight: Style.bar.iconSize
      tint: button.foreground
      topTint: root.asking ? root.urgent : tint
      topLift: root.asking ? 3 : 0
      dim: root.iconDim
    }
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
      width: parent.width * Math.max(0, Math.min(1, parent.value))
      color: parent.alarming ? root.urgent : root.foreground
    }
  }

  component Entry: Item {
    id: entry
    property int stop: -2
    property string glyph: ""
    property color glyphColor: root.dim
    property string title: ""
    property string titleSuffix: ""
    property string subPrefix: ""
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

      TextMetrics {
        id: titleMetrics
        font.family: root.fontFamily
        font.pixelSize: Style.font.body
        font.bold: entry.strong
        text: entry.title
      }

      TextMetrics {
        id: titleSuffixMetrics
        font.family: root.fontFamily
        font.pixelSize: Style.font.body
        text: entry.titleSuffix
      }

      Flow {
        id: titleFlow
        width: parent.width
        spacing: Style.space(5)
        T {
          id: titleText
          width: entry.titleSuffix !== "" ? Math.min(Math.ceil(titleMetrics.advanceWidth) + 1, titleFlow.width) : titleFlow.width
          text: entry.title
          font.bold: entry.strong
          color: entry.muted ? root.dim : root.foreground
          wrapMode: Text.Wrap
          maximumLineCount: 2
        }
        T {
          visible: entry.titleSuffix !== ""
          width: visible ? Math.min(Math.ceil(titleSuffixMetrics.advanceWidth) + 1, titleFlow.width) : 0
          text: entry.titleSuffix
          font.bold: false
          color: root.dim
          elide: Text.ElideRight
        }
      }

      TextMetrics {
        id: subPrefixMetrics
        font.family: root.fontFamily
        font.pixelSize: Style.font.caption
        text: entry.subPrefix
      }

      TextMetrics {
        id: subTailMetrics
        font.family: root.fontFamily
        font.pixelSize: Style.font.caption
        text: entry.sub
      }

      Row {
        visible: entry.subPrefix !== ""
        width: parent.width
        spacing: Style.space(4)
        Dim {
          id: subPrefixText
          text: entry.subPrefix
          color: root.foreground
          width: Math.min(
            Math.ceil(subPrefixMetrics.advanceWidth) + 1,
            Math.max(parent.width * 0.45, parent.width - Math.ceil(subTailMetrics.advanceWidth) - parent.spacing - 2)
          )
        }
        Dim {
          visible: entry.sub !== ""
          text: entry.sub
          color: entry.subColor
          width: Math.max(0, parent.width - subPrefixText.width - parent.spacing)
        }
      }

      Dim {
        width: parent.width
        text: entry.sub
        visible: entry.subPrefix === "" && text !== ""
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
      anchors.right: parent.right
      anchors.verticalCenter: parent.verticalCenter
      text: visible ? entry.fold : ""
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
      text: entry.titleSuffix !== "" ? (entry.title + " " + entry.titleSuffix) : entry.title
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
      height: fold.roomy ? Style.space(6) : 0
    }
    PanelSeparator {
      foreground: root.foreground
    }
    Item {
      width: parent.width
      implicitHeight: fh.implicitHeight + Style.space(20)

      CursorSurface {
        anchors.fill: parent
        anchors.topMargin: Style.space(3)
        anchors.bottomMargin: Style.space(3)
        anchors.leftMargin: -Style.space(8)
        anchors.rightMargin: -Style.space(8)
        hasCursor: fold.row.folds && fold.row.stop >= 0 && fold.row.stop === root.cursor
        foreground: root.foreground
      }

      PanelSectionHeader {
        id: fh
        anchors.verticalCenter: parent.verticalCenter
        text: fold.row.label.toUpperCase()
        foreground: fold.row.hotLabel ? root.urgent : root.foreground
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
        color: fold.row.hot && !fold.row.open ? root.urgent : root.dim
      }

      T {
        id: chev
        visible: fold.row.folds
        anchors.right: parent.right
        anchors.verticalCenter: parent.verticalCenter
        text: visible ? (fold.row.open ? "󰅀" : "󰅂") : ""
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

    readonly property var d: root.singleDisplay

    Dim {
      visible: !sb.d
      text: "Reading host stats…"
    }

    Item {
      visible: !!(sb.d && sb.d.cpuRatio !== undefined && sb.d.cpuRatio !== null)
      width: sb.width
      implicitHeight: cpuLabelText.implicitHeight
      T {
        id: cpuLabelText
        text: "CPU"
        font.pixelSize: Style.font.bodySmall
        width: Style.space(64)
      }
      Meter {
        anchors.left: cpuLabelText.right
        anchors.right: cpuValueText.left
        anchors.rightMargin: Style.space(12)
        anchors.verticalCenter: parent.verticalCenter
        value: sb.d && sb.d.cpuRatio !== undefined ? sb.d.cpuRatio : 0
        alarming: value > 0.9
      }
      T {
        id: cpuValueText
        anchors.right: parent.right
        text: sb.d ? sb.d.cpuLabel : ""
        width: Style.space(92)
        horizontalAlignment: Text.AlignRight
        font.pixelSize: Style.font.bodySmall
      }
    }

    Item {
      visible: !!(sb.d && sb.d.memoryRatio !== undefined && sb.d.memoryRatio !== null)
      width: sb.width
      implicitHeight: memLabelText.implicitHeight
      T {
        id: memLabelText
        text: "Memory"
        font.pixelSize: Style.font.bodySmall
        width: Style.space(64)
      }
      Meter {
        anchors.left: memLabelText.right
        anchors.right: memValueText.left
        anchors.rightMargin: Style.space(12)
        anchors.verticalCenter: parent.verticalCenter
        value: sb.d && sb.d.memoryRatio !== undefined ? sb.d.memoryRatio : 0
        alarming: value > 0.9
      }
      T {
        id: memValueText
        anchors.right: parent.right
        text: sb.d ? sb.d.memoryLabel : ""
        width: Style.space(92)
        horizontalAlignment: Text.AlignRight
        font.pixelSize: Style.font.bodySmall
      }
    }

    Item {
      visible: !!(sb.d && sb.d.loadLabel)
      width: parent.width
      implicitHeight: loadLabel.implicitHeight
      T {
        id: loadLabel
        text: "Load"
        font.pixelSize: Style.font.bodySmall
      }
      T {
        anchors.right: parent.right
        text: sb.d ? sb.d.loadLabel : ""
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

  component RowLoader: Loader {
    id: cell
    required property var modelData
    required property int index
    property var listRef: []
    property var scrollHost: null
    property var scrollContent: null

    width: parent ? parent.width : 0
    sourceComponent: modelData.t === "head"
      ? foldRow
      : modelData.t === "server"
        ? serverRow
        : modelData.t === "host"
          ? hostRow
          : modelData.t === "need"
            ? needRow
            : modelData.t === "run"
              ? runRow
              : modelData.t === "ready"
                ? readyRow
                : queueRow

    Connections {
      target: root
      function onCursorChanged() {
        if (cell.scrollHost && cell.scrollContent && cell.modelData.stop >= 0 && cell.modelData.stop === root.cursor && cell.scrollHost.contentHeight > cell.scrollHost.height) {
          var pos = cell.mapToItem(cell.scrollContent, 0, 0).y
          if (pos < cell.scrollHost.contentY) {
            cell.scrollHost.contentY = Math.max(0, pos - Style.space(6))
          } else if (pos + cell.height > cell.scrollHost.contentY + cell.scrollHost.height) {
            cell.scrollHost.contentY = Math.min(cell.scrollHost.contentHeight - cell.scrollHost.height, pos + cell.height - cell.scrollHost.height + Style.space(6))
          }
        }
      }
    }

    Component {
      id: foldRow
      Fold {
        row: cell.modelData
        roomy: cell.index > 0 && cell.listRef[cell.index - 1] && cell.listRef[cell.index - 1].t !== "head" && cell.listRef[cell.index - 1].t !== "server"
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
        readonly property var st: root.statsByServer[s.id]
        readonly property string statsTrail: st && st.display && st.display.rowSummary ? st.display.rowSummary : ""
        bottomPadding: Style.space(3)
        Entry {
          stop: cell.modelData.stop
          title: parent.s.name
          trail: parent.s.state === "connected" && parent.statsTrail ? parent.statsTrail : parent.s.trail
          trailColor: parent.s.actionable ? root.urgent : root.dim
          onActivated: root.activateRow(cell.modelData)
        }
      }
    }

    Component {
      id: needRow
      Column {
        readonly property var it: cell.modelData.e
        bottomPadding: Style.space(3)
        Entry {
          stop: cell.modelData.stop
          strong: true
          glyph: root.glyphFor(parent.it.kind)
          glyphColor: root.urgent
          title: parent.it.title || ""
          subPrefix: parent.it.projectName || ""
          sub: parent.it.subTail || ""
          trail: root.ageMs(parent.it.since)
          trailColor: root.urgent
          onActivated: root.activateRow(cell.modelData)
        }
      }
    }

    Component {
      id: runRow
      Column {
        readonly property var it: cell.modelData.e
        bottomPadding: Style.space(3)
        Entry {
          stop: cell.modelData.stop
          glyph: "󰧞"
          glyphColor: root.foreground
          title: parent.it.title || ""
          subPrefix: parent.it.projectName || ""
          sub: parent.it.subTail || ""
          trail: root.ageMs(parent.it.since)
          onActivated: root.activateRow(cell.modelData)
        }
      }
    }

    Component {
      id: readyRow
      Column {
        readonly property var it: cell.modelData.e
        bottomPadding: Style.space(3)
        Entry {
          stop: cell.modelData.stop
          glyph: parent.it.prNumber ? "󰓂" : "󰄬"
          glyphColor: root.accent
          title: parent.it.title || ""
          subPrefix: parent.it.projectName || ""
          sub: parent.it.subTail || ""
          trail: root.shortAgoMs(parent.it.since)
          onActivated: root.activateRow(cell.modelData)
        }
      }
    }

    Component {
      id: queueRow
      Column {
        readonly property var p: cell.modelData.e
        bottomPadding: Style.space(3)
        Entry {
          stop: cell.modelData.stop
          title: parent.p.name
          titleSuffix: parent.p.serverTag || ""
          sub: parent.p.queue.frontLabel || ""
          subLines: 2
          subColor: parent.p.queue.stopped ? root.urgent : root.dim
          trail: parent.p.queue.summary || ""
          onActivated: root.activateRow(cell.modelData)
        }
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
      id: catcher
      anchors.fill: parent
      readonly property real bodyNaturalHeight: root.effectiveSection === ""
        ? summaryCol.implicitHeight
        : (topPinnedCol.implicitHeight + midCol.implicitHeight + bottomPinnedCol.implicitHeight)
      implicitHeight: hero.implicitHeight
        + (actionBox.visible ? Style.space(10) + actionBox.implicitHeight : 0)
        + (root.hasSnapshot ? Style.space(10) + bodyNaturalHeight : 0)
      onMoveRequested: function(dx, dy) { root.moveCursor(dx, dy) }
      onActivateRequested: root.activateCursor()
      onCloseRequested: root.close()
      onTabRequested: function(direction) { root.switchPanel(direction) }

      PanelHero {
        id: hero
        anchors.top: parent.top
        anchors.left: parent.left
        anchors.right: parent.right
        title: "Hyprlayer"
        meta: root.heroMeta
        foreground: root.foreground
        fontFamily: root.fontFamily
        iconComponent: Component {
          Mark {
            size: Style.font.display
            tint: root.foreground
            topTint: root.asking ? root.urgent : tint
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
        id: actionBox
        anchors.top: hero.bottom
        anchors.topMargin: Style.space(10)
        anchors.left: parent.left
        anchors.right: parent.right
        active: root.actionLabel !== "" || root.actionNote !== ""
        visible: active
        sourceComponent: Column {
          spacing: Style.space(12)
          PanelSeparator { foreground: root.foreground }
          Action {
            text: root.actionNote
            label: root.actionLabel
            onTriggered: root.openApp()
          }
        }
      }

      Flickable {
        id: summaryFlick
        anchors.top: actionBox.visible ? actionBox.bottom : hero.bottom
        anchors.topMargin: Style.space(10)
        anchors.bottom: parent.bottom
        anchors.left: parent.left
        anchors.right: parent.right
        anchors.leftMargin: -Style.space(10)
        anchors.rightMargin: -Style.space(10)
        visible: root.hasSnapshot && root.effectiveSection === ""
        opacity: root.link === "lost" ? 0.7 : 1
        contentWidth: width
        contentHeight: summaryCol.implicitHeight
        clip: true
        interactive: contentHeight > height
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar { policy: ScrollBar.AlwaysOff }

        Column {
          id: summaryCol
          x: Style.space(10)
          width: summaryFlick.width - Style.space(20)
          Repeater {
            model: root.effectiveSection === "" ? root.layoutSlices.top : []
            RowLoader {
              listRef: root.layoutSlices.top
              scrollHost: summaryFlick
              scrollContent: summaryCol
            }
          }
        }
      }

      Item {
        id: expandedBody
        anchors.top: actionBox.visible ? actionBox.bottom : hero.bottom
        anchors.topMargin: Style.space(10)
        anchors.bottom: parent.bottom
        anchors.left: parent.left
        anchors.right: parent.right
        visible: root.hasSnapshot && root.effectiveSection !== ""
        opacity: root.link === "lost" ? 0.7 : 1

        Column {
          id: topPinnedCol
          anchors.top: parent.top
          anchors.left: parent.left
          anchors.right: parent.right
          Repeater {
            model: root.effectiveSection !== "" ? root.layoutSlices.top : []
            RowLoader {
              listRef: root.layoutSlices.top
            }
          }
        }

        Column {
          id: bottomPinnedCol
          anchors.bottom: parent.bottom
          anchors.left: parent.left
          anchors.right: parent.right
          Repeater {
            model: root.effectiveSection !== "" ? root.layoutSlices.bottom : []
            RowLoader {
              listRef: root.layoutSlices.bottom
            }
          }
        }

        Flickable {
          id: midFlick
          anchors.top: topPinnedCol.bottom
          anchors.bottom: bottomPinnedCol.top
          anchors.left: parent.left
          anchors.right: parent.right
          anchors.leftMargin: -Style.space(10)
          anchors.rightMargin: -Style.space(10)
          contentWidth: width
          contentHeight: midCol.implicitHeight
          clip: true
          interactive: contentHeight > height
          boundsBehavior: Flickable.StopAtBounds
          ScrollBar.vertical: ScrollBar { policy: ScrollBar.AlwaysOff }

          Column {
            id: midCol
            x: Style.space(10)
            width: midFlick.width - Style.space(26)
            Repeater {
              model: root.effectiveSection !== "" ? root.layoutSlices.mid : []
              RowLoader {
                listRef: root.layoutSlices.mid
                scrollHost: midFlick
                scrollContent: midCol
              }
            }
          }
        }

        Rectangle {
          visible: midFlick.contentHeight > midFlick.height
          anchors.right: midFlick.right
          anchors.rightMargin: Style.space(2)
          y: midFlick.y + Math.max(Style.space(2), midFlick.visibleArea.yPosition * midFlick.height)
          width: Style.space(3)
          height: Math.max(Style.space(24), Math.min(midFlick.height - Style.space(4), midFlick.visibleArea.heightRatio * midFlick.height))
          radius: width / 2
          color: root.dim
          opacity: 0.55
        }
      }
    }
  }
}
