.pragma library

var service = null
var panels = []
var nextId = 1

function acquire(componentUrl, binary) {
  var id = nextId++
  if (!service) {
    var comp = Qt.createComponent(componentUrl)
    if (comp.status === Component.Ready) {
      service = comp.createObject(null, { binary: binary })
    } else {
      console.warn("hyprlayer.status: failed to load FeedService:", comp.errorString())
    }
  } else if (binary && service.binary !== binary) {
    service.binary = binary
  }
  panels.push(id)
  return { id: id, service: service }
}

function release(id) {
  panels = panels.filter(function(p) { return p !== id })
  if (service) {
    service.setPanelOpen(id, false)
  }
  if (panels.length === 0 && service) {
    var old = service
    service = null
    old.destroy()
  }
}
