import AppKit
import CoreGraphics
import Foundation

private let minimumWindowExtent = 64.0

// WindowServer samples visibility somewhere inside each query. A negative query
// therefore proves absence at its START at the latest, not at its return time.
// Keep a conservative bracket even when the query itself stalls.
private struct WindowTiming {
  var lastAbsent: UInt64

  mutating func observe(visible: Bool, started: UInt64, ended: UInt64)
    -> (midpoint: UInt64, uncertainty: UInt64)?
  {
    precondition(started >= lastAbsent && ended >= started)
    if !visible {
      lastAbsent = started
      return nil
    }
    let uncertainty = (ended - lastAbsent) / 2
    return (lastAbsent + uncertainty, uncertainty)
  }
}

private struct PasteboardSnapshot: Codable, Equatable {
  let items: [[String: Data]]
}

private func isCandidateWindow(
  ownerPID: pid_t,
  wantedPID: pid_t,
  layer: Int,
  alpha: Double,
  bounds: CGRect
) -> Bool {
  ownerPID == wantedPID
    && layer == 0
    && alpha > 0.01
    && bounds.width >= minimumWindowExtent
    && bounds.height >= minimumWindowExtent
}

private func hasOnscreenWindow(pid: pid_t) -> Bool {
  let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
  guard
    let windows = CGWindowListCopyWindowInfo(options, kCGNullWindowID)
      as? [[CFString: Any]]
  else {
    return false
  }

  return windows.contains { window in
    guard
      let owner = window[kCGWindowOwnerPID] as? NSNumber,
      let layer = window[kCGWindowLayer] as? NSNumber,
      let alpha = window[kCGWindowAlpha] as? NSNumber,
      let rawBounds = window[kCGWindowBounds] as? NSDictionary,
      let bounds = CGRect(dictionaryRepresentation: rawBounds)
    else {
      return false
    }
    return isCandidateWindow(
      ownerPID: owner.int32Value,
      wantedPID: pid,
      layer: layer.intValue,
      alpha: alpha.doubleValue,
      bounds: bounds
    )
  }
}

final class LaunchResult: @unchecked Sendable {
  private let lock = NSLock()
  private var application: NSRunningApplication?
  private var error: Error?

  func finish(application: NSRunningApplication?, error: Error?) {
    lock.lock()
    self.application = application
    self.error = error
    lock.unlock()
  }

  func snapshot() -> (NSRunningApplication?, Error?) {
    lock.lock()
    defer { lock.unlock() }
    return (application, error)
  }
}

private func milliseconds(_ nanoseconds: UInt64) -> Double {
  Double(nanoseconds) / 1_000_000.0
}

private func fail(_ message: String) -> Never {
  FileHandle.standardError.write(Data("benchmark-window-observer: \(message)\n".utf8))
  exit(1)
}

private func savePasteboard(to path: String) {
  var items: [[String: Data]] = []
  for item in NSPasteboard.general.pasteboardItems ?? [] {
    var savedItem: [String: Data] = [:]
    for type in item.types {
      guard let data = item.data(forType: type) else {
        fail("reading pasteboard type \(type.rawValue)")
      }
      savedItem[type.rawValue] = data
    }
    items.append(savedItem)
  }
  do {
    let encoder = PropertyListEncoder()
    encoder.outputFormat = .binary
    let data = try encoder.encode(PasteboardSnapshot(items: items))
    try data.write(to: URL(fileURLWithPath: path), options: .atomic)
  } catch {
    fail("saving pasteboard: \(error.localizedDescription)")
  }
}

private func restorePasteboard(from path: String) {
  do {
    let data = try Data(contentsOf: URL(fileURLWithPath: path))
    let snapshot = try PropertyListDecoder().decode(PasteboardSnapshot.self, from: data)
    let items = snapshot.items.map { savedItem in
      let item = NSPasteboardItem()
      for (rawType, value) in savedItem {
        guard item.setData(value, forType: NSPasteboard.PasteboardType(rawValue: rawType)) else {
          fail("restoring pasteboard type \(rawType)")
        }
      }
      return item
    }
    NSPasteboard.general.clearContents()
    if !items.isEmpty && !NSPasteboard.general.writeObjects(items) {
      fail("writing restored pasteboard items")
    }
  } catch {
    fail("restoring pasteboard: \(error.localizedDescription)")
  }
}

private func selfTest() {
  var timing = WindowTiming(lastAbsent: 1_000)
  precondition(timing.observe(visible: false, started: 1_100, ended: 1_400) == nil)
  let delayed = timing.observe(visible: true, started: 1_500, ended: 1_900)!
  precondition(delayed.midpoint == 1_500 && delayed.uncertainty == 400)
  // The first query may already see the window; absence is then only known at
  // the launch request. Do not invent a later negative observation.
  var immediate = WindowTiming(lastAbsent: 1_000)
  let first = immediate.observe(visible: true, started: 1_200, ended: 1_600)!
  precondition(first.midpoint == 1_300 && first.uncertainty == 300)
  let normal = CGRect(x: 10, y: 20, width: 900, height: 600)
  precondition(isCandidateWindow(ownerPID: 42, wantedPID: 42, layer: 0, alpha: 1, bounds: normal))
  precondition(!isCandidateWindow(ownerPID: 41, wantedPID: 42, layer: 0, alpha: 1, bounds: normal))
  precondition(!isCandidateWindow(ownerPID: 42, wantedPID: 42, layer: 1, alpha: 1, bounds: normal))
  precondition(!isCandidateWindow(ownerPID: 42, wantedPID: 42, layer: 0, alpha: 0, bounds: normal))
  precondition(
    !isCandidateWindow(
      ownerPID: 42,
      wantedPID: 42,
      layer: 0,
      alpha: 1,
      bounds: CGRect(x: 0, y: 0, width: 32, height: 32)
    )
  )
  let snapshot = PasteboardSnapshot(items: [
    ["public.utf8-plain-text": Data("hello".utf8)],
    ["public.data": Data([0, 1, 2, 255])],
  ])
  let encoded = try! PropertyListEncoder().encode(snapshot)
  precondition(
    try! PropertyListDecoder().decode(PasteboardSnapshot.self, from: encoded) == snapshot)
  print("ok")
}

var arguments = Array(CommandLine.arguments.dropFirst())
if arguments == ["--self-test"] {
  selfTest()
  exit(0)
}
if arguments.count == 2, arguments[0] == "--save-pasteboard" {
  savePasteboard(to: arguments[1])
  exit(0)
}
if arguments.count == 2, arguments[0] == "--restore-pasteboard" {
  restorePasteboard(from: arguments[1])
  exit(0)
}

var timeoutMilliseconds = 20_000
if arguments.first == "--timeout-ms" {
  guard arguments.count >= 3, let parsed = Int(arguments[1]), parsed > 0 else {
    fail("--timeout-ms needs a positive integer")
  }
  timeoutMilliseconds = parsed
  arguments.removeFirst(2)
}

guard let appPath = arguments.first else {
  fail("usage: benchmark-window-observer [--timeout-ms N] APP [ARG ...]")
}
arguments.removeFirst()

let appURL = URL(fileURLWithPath: appPath)
guard appURL.pathExtension == "app", let bundle = Bundle(url: appURL) else {
  fail("not an application bundle: \(appPath)")
}
guard let bundleIdentifier = bundle.bundleIdentifier, !bundleIdentifier.isEmpty else {
  fail("application has no bundle identifier: \(appPath)")
}
let canonicalAppURL = appURL.resolvingSymlinksInPath().standardizedFileURL

private func isTargetApplication(_ application: NSRunningApplication, canonicalURL: URL) -> Bool {
  application.bundleURL?.resolvingSymlinksInPath().standardizedFileURL == canonicalURL
}

private func foreignApplications(bundleIdentifier: String, canonicalURL: URL)
  -> [NSRunningApplication]
{
  NSRunningApplication.runningApplications(withBundleIdentifier: bundleIdentifier)
    .filter { !isTargetApplication($0, canonicalURL: canonicalURL) }
}

private func describe(_ applications: [NSRunningApplication]) -> String {
  applications.map { application in
    "pid \(application.processIdentifier) at \(application.bundleURL?.path ?? "an unknown bundle")"
  }.joined(separator: ", ")
}

let runningAtStart = NSRunningApplication.runningApplications(
  withBundleIdentifier: bundleIdentifier
)
guard runningAtStart.isEmpty else {
  fail(
    "another app with bundle identifier \(bundleIdentifier) is already running: "
      + describe(runningAtStart)
  )
}
// Resolve the shared workspace and pay the first WindowServer query cost before the
// measurement begins. The helper is a fresh process for every sample, so leaving either
// lazy initialization below the timer would add observer setup time to every app equally
// but would not be part of the application's launch.
let workspace = NSWorkspace.shared
_ = hasOnscreenWindow(pid: -1)
let configuration = NSWorkspace.OpenConfiguration()
configuration.arguments = arguments
configuration.environment = ProcessInfo.processInfo.environment
configuration.activates = true
configuration.addsToRecentItems = false
configuration.createsNewApplicationInstance = true
configuration.promptsUserIfNeeded = false

let result = LaunchResult()
let started = DispatchTime.now().uptimeNanoseconds
workspace.openApplication(at: appURL, configuration: configuration) { application, error in
  result.finish(application: application, error: error)
}

let deadline = started + UInt64(timeoutMilliseconds) * 1_000_000
var launchedPID: pid_t?
private var timing = WindowTiming(lastAbsent: started)
var probes = 0

while DispatchTime.now().uptimeNanoseconds < deadline {
  let (completedApplication, launchError) = result.snapshot()
  if let launchError {
    if let pid = launchedPID {
      print("\(pid)\tlaunch-error\tlaunch-error\tlaunch-error\t\(probes)")
    }
    fail("launching \(appPath): \(launchError.localizedDescription)")
  }

  if launchedPID == nil {
    if let completedApplication {
      guard isTargetApplication(completedApplication, canonicalURL: canonicalAppURL) else {
        fail(
          "LaunchServices returned pid \(completedApplication.processIdentifier) from "
            + "\(completedApplication.bundleURL?.path ?? "an unknown bundle") instead of \(appPath)"
        )
      }
      launchedPID = completedApplication.processIdentifier
    } else {
      launchedPID =
        NSRunningApplication
        .runningApplications(withBundleIdentifier: bundleIdentifier)
        .first {
          isTargetApplication($0, canonicalURL: canonicalAppURL)
        }?
        .processIdentifier
    }
  } else if let earlyPID = launchedPID,
    let completedApplication,
    completedApplication.processIdentifier != earlyPID
  {
    print("\(earlyPID)\tpid-mismatch\tpid-mismatch\tpid-mismatch\t\(probes)")
    fail(
      "LaunchServices callback pid \(completedApplication.processIdentifier) did not match "
        + "early exact-bundle pid \(earlyPID)"
    )
  }

  if let pid = launchedPID {
    let probeStarted = DispatchTime.now().uptimeNanoseconds
    let visible = hasOnscreenWindow(pid: pid)
    let probeEnded = DispatchTime.now().uptimeNanoseconds
    probes += 1
    if let observed = timing.observe(visible: visible, started: probeStarted, ended: probeEnded) {
      let foreign = foreignApplications(
        bundleIdentifier: bundleIdentifier,
        canonicalURL: canonicalAppURL
      )
      if !foreign.isEmpty {
        print("\(pid)\tcontended\tcontended\tcontended\t\(probes)")
        fail(
          "competing app with bundle identifier \(bundleIdentifier) appeared during launch: "
            + describe(foreign)
        )
      }
      let upper = probeEnded
      print(
        String(
          format: "%d\t%.3f\t%.3f\t%.3f\t%d",
          pid,
          milliseconds(upper - started),
          milliseconds(observed.midpoint - started),
          milliseconds(observed.uncertainty),
          probes
        )
      )
      exit(0)
    }
    if kill(pid, 0) != 0 && errno == ESRCH {
      fail("application process \(pid) exited before presenting a window")
    }
  }

  RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 0.001))
}

if let pid = launchedPID {
  let foreign = foreignApplications(
    bundleIdentifier: bundleIdentifier,
    canonicalURL: canonicalAppURL
  )
  if !foreign.isEmpty {
    print("\(pid)\tcontended\tcontended\tcontended\t\(probes)")
    fail(
      "competing app with bundle identifier \(bundleIdentifier) appeared during launch: "
        + describe(foreign)
    )
  }
  print("\(pid)\ttimeout\ttimeout\ttimeout\t\(probes)")
  fail("timed out after \(timeoutMilliseconds) ms waiting for an on-screen window from pid \(pid)")
}
fail("timed out after \(timeoutMilliseconds) ms waiting for \(appPath) to launch")
