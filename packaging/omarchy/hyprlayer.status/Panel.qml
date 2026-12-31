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
    mergeConflict: "󰘭"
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

  function projectTrail(p) {
    if (p.hasNeed) {
      var wait = ageMs(p.headlineSince)
      if (p.runningLabel && wait) return p.runningLabel + " · " + wait
      return p.runningLabel || wait
    }
    return p.runningLabel || shortAgoMs(p.lastActiveAt)
  }

  function openApp() {
    if (!appCommand) return
    Quickshell.execDetached([appCommand])
    root.close()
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
    if (section && section !== "projects" && section !== "queue" && section !== "server") {
      var keep = (lastSnapshot.projects || []).some(function(p) {
        return p.key === section && p.expandable
      })
      if (!keep) section = ""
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
  readonly property int totalNeeds: rollup ? rollup.needs : 0
  readonly property int totalRunning: rollup ? rollup.running : 0
  readonly property int collapsedProjects: rollup ? rollup.collapsedProjects : projects.length
  readonly property var queuedProjects: projects.filter(function(p) { return !!(p.queue && p.queue.active) })
  readonly property bool anyQueueStopped: !!(rollup && rollup.queueStopped)

  readonly property bool hasSnapshot: lastSnapshot !== null && !fresh && (link === "live" || link === "lost")
  readonly property bool working: link === "live" && totalRunning > 0
  readonly property bool asking: link === "live" && totalNeeds > 0
  readonly property real iconDim: !anyServerConnected ? 0.4 : (working || asking) ? 1 : 0.5

  readonly property string effectiveSection: {
    if (section !== "") return section
    if (projects.length === 0 && !userCollapsedServer) return "server"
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
    var chosen = projects.some(function(p) { return p.key === effectiveSection && p.expandable })
    var n = whole ? projects.length : collapsedProjects
    if (effectiveSection === "queue" || (effectiveSection === "server" && projects.length > 0)) n = 0
    var projectsFolds = projects.length > 0 && (whole || n < projects.length)
    var projectsNote = whole
      ? String(projects.length)
      : n === 0
        ? (rollup ? rollup.projectsHiddenNote : "")
        : (rollup ? rollup.projectsCollapsedNote : "")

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
      var open = p.key === effectiveSection
      add({ t: "project", e: p, key: p.key, open: open, bare: chosen })
      if (open) {
        p.needs.forEach(function(need) { add({ t: "agent", isNeed: true, e: need }) })
        p.running.forEach(function(run) { add({ t: "agent", isNeed: false, e: run }) })
      }
    })

    if (queuedProjects.length > 0) {
      var queueOpen = effectiveSection === "queue"
      add({
        t: "head",
        key: "queue",
        label: "Queue",
        open: queueOpen,
        folds: true,
        hot: anyQueueStopped && !queueOpen,
        note: rollup ? rollup.queueSummary : ""
      })
      if (queueOpen) {
        queuedProjects.forEach(function(p) { add({ t: "queue", e: p }) })
      }
    }

    var serverOpen = effectiveSection === "server"
    var srvNote = manyServers
      ? (serverOpen ? String(servers.length) : (rollup ? rollup.serversSummary : ""))
      : (serverOpen ? singleServerOpenNote : (singleDisplay && singleDisplay.headerSummary ? singleDisplay.headerSummary : (lastSnapshot && lastSnapshot.serverVersion ? "v" + lastSnapshot.serverVersion : "")))
    add({
      t: "head",
      key: "server",
      label: manyServers ? "Servers" : "Server",
      open: serverOpen,
      folds: true,
      hot: manyServers && !!(rollup && rollup.serversAttention),
      note: srvNote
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
      if (row.e.expandable) {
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
      if (cur && cur.t === "project" && cur.e.expandable) {
        if (dx > 0 && !cur.open) { section = cur.key; return }
        if (dx < 0 && cur.open) { section = ""; return }
      }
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
          width: visible ? Math.min(Math.ceil(implicitWidth) + 1, titleFlow.width) : 0
          text: entry.titleSuffix
          font.bold: false
          color: root.dim
          elide: Text.ElideRight
        }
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
        color: fold.row.hot && !fold.row.open ? root.urgent : root.dim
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
        ScrollBar.vertical: ScrollBar {
          policy: flick.contentHeight > flick.height ? ScrollBar.AlwaysOn : ScrollBar.AlwaysOff
          width: Style.space(4)
          contentItem: Rectangle {
            implicitWidth: Style.space(4)
            radius: Style.space(2)
            color: root.dim
            opacity: 0.55
          }
        }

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
                    id: projectRow
                    Column {
                      id: pr
                      readonly property var p: cell.modelData.e
                      bottomPadding: Style.space(3)
                      Entry {
                        stop: cell.modelData.stop
                        strong: pr.p.hasNeed
                        title: pr.p.name
                        titleSuffix: pr.p.serverTag || ""
                        glyph: pr.p.hasNeed ? root.glyphFor(pr.p.headlineKind) : (pr.p.running.length > 0 ? "󰧞" : " ")
                        glyphColor: pr.p.hasNeed ? root.urgent : root.dim
                        sub: cell.modelData.bare ? "" : pr.p.sub
                        subLines: 2
                        subColor: pr.p.hasNeed ? root.foreground : root.dim
                        trail: root.projectTrail(pr.p)
                        fold: cell.modelData.open ? "󰅀" : (pr.p.expandable ? "󰅂" : "")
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
                        glyph: ag.isNeed ? root.glyphFor(ag.e.kind) : " "
                        glyphColor: root.urgent
                        title: ag.e.title || ""
                        sub: ag.isNeed ? (ag.e.label || "") : (ag.e.sub || "")
                        trail: root.ageMs(ag.e.since)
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
              }
            }
          }
        }
      }
    }
  }
}
