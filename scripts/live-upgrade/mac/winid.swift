// winid <pid>…: the on-screen window ids of those processes, largest first.
import CoreGraphics
import Foundation

let pids = Set(CommandLine.arguments.dropFirst().compactMap { Int($0) })
let windows = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID)
    as? [[String: Any]] ?? []
let ids = windows
    .filter { pids.contains($0[kCGWindowOwnerPID as String] as? Int ?? -1) }
    .compactMap { window -> (Int, Double)? in
        guard let id = window[kCGWindowNumber as String] as? Int,
              let bounds = window[kCGWindowBounds as String] as? [String: Double] else { return nil }
        return (id, (bounds["Width"] ?? 0) * (bounds["Height"] ?? 0))
    }
    .filter { $0.1 > 10_000 }
    .sorted { $0.1 > $1.1 }
for (id, _) in ids { print(id) }
