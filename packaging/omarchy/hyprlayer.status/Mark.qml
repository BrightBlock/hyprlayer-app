import QtQuick
import QtQuick.Shapes

Item {
  id: root
  readonly property real artworkWidth: 24
  readonly property real artworkHeight: 20.5
  property real size: 16
  property real paintedHeight: 0
  property color tint: "white"
  property color topTint: tint
  property real topLift: 0
  property real dim: 1
  readonly property bool fitToHeight: paintedHeight > 0
  readonly property real u: fitToHeight ? paintedHeight / artworkHeight : size / artworkWidth
  implicitWidth: fitToHeight ? artworkWidth * u : size
  implicitHeight: fitToHeight ? paintedHeight : size
  width: implicitWidth
  height: implicitHeight

  component Layer: ShapePath {
    strokeWidth: -1
    strokeColor: "transparent"
  }

  Shape {
    anchors.fill: parent
    preferredRendererType: Shape.CurveRenderer
    transform: [
      Scale { xScale: root.u; yScale: root.u },
      Translate { y: root.fitToHeight ? 0 : root.u }
    ]

    Layer {
      fillColor: Qt.rgba(root.tint.r, root.tint.g, root.tint.b, 0.5 * root.dim)
      PathSvg { path: "M0 14.5 L2.8 13.1 L12 17.7 L21.2 13.1 L24 14.5 L12 20.5 Z" }
    }
    Layer {
      fillColor: Qt.rgba(root.tint.r, root.tint.g, root.tint.b, 0.75 * root.dim)
      PathSvg { path: "M0 10.2 L2.8 8.8 L12 13.4 L21.2 8.8 L24 10.2 L12 16.2 Z" }
    }
    Layer {
      fillColor: Qt.rgba(root.topTint.r, root.topTint.g, root.topTint.b, root.dim)
      PathSvg {
        path: "M12 " + (-root.topLift)
          + " L24 " + (6 - root.topLift)
          + " L12 " + (12 - root.topLift)
          + " L0 " + (6 - root.topLift) + " Z"
      }
    }
  }
}
