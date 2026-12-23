// Smoke test of `import AgentUsage` from Swift with the exchange alone (agent_usage.h): what a
// program on the minimal library can do. The direct read is smoke.swift's.
import AgentUsage
import Foundation

func fail(_ s: String) -> Never { FileHandle.standardError.write(Data(("FAIL: " + s + "\n").utf8)); exit(1) }

typealias Object = [String: Any]

/// One call: a request object in, the answer read and released.
func call(_ f: (UnsafePointer<CChar>?) -> UnsafeMutablePointer<CChar>?, _ request: Object) -> Object {
    guard let data = try? JSONSerialization.data(withJSONObject: request),
          let p = f(String(decoding: data, as: UTF8.self)) else { fail("no answer") }
    defer { au_free(p) }
    guard let v = try? JSONSerialization.jsonObject(with: Data(String(cString: p).utf8)) as? Object else { fail("no object") }
    return v
}

print("agent-usage", String(cString: au_version()))
guard let p = au_providers() else { fail("au_providers returned NULL") }
let providers = String(cString: p); au_free(p)
guard providers.contains("\"claude_code\"") else { fail("providers: \(providers)") }

let seat = "anthropic/s-9de432187002a1d3"
let key = call(au_v2_seat_key, ["vendor": "anthropic", "accountId": "acct-example", "organizationId": "org-personal"])
guard key["seatKey"] as? String == seat else { fail("seat key: \(key)") }

// a full five hours and a week ahead of its time, published under a peer's root
let peer = FileManager.default.temporaryDirectory.appendingPathComponent("agent-usage-smoke-\(UUID().uuidString)")
defer { try? FileManager.default.removeItem(at: peer) }
let now = 1_798_016_580                                       // 23 December 2026, 09:03:00 UTC
func window(_ id: String, _ seconds: Int, _ used: String, _ resets: String) -> Object {
    ["id": id, "scope": "all", "cadence": ["kind": "fixed", "seconds": seconds], "state": "active", "unit": "percent",
     "used": used, "limit": "100", "resetsAt": resets, "observedAt": "2026-12-23T09:00:00Z", "timeBasis": "source",
     "source": "subscription_api"]
}
let published = call(au_v2_observe, [
    "now": now, "ownerRoot": peer.path, "identity": ["verifiedSeatKey": seat],
    "record": ["schemaVersion": 2, "producerVersion": "1.0", "vendor": "anthropic", "product": "claude", "seatKey": seat,
               "windows": [window("five_hour", 18_000, "100", "2026-12-23T11:00:00Z"),
                           window("weekly", 604_800, "62", "2026-12-27T09:03:00Z")],
               "credits": [Object](), "checks": [Object]()] as Object])
guard published["published"] as? Bool == true else { fail("observe: \(published)") }

let listed = call(au_v2_list_peer_seats, ["now": now, "peerRoots": [peer.path]])
guard let seats = listed["seats"] as? [Object], seats.count == 1, seats[0]["seatKey"] as? String == seat,
      seats[0]["ageSeconds"] as? Int == 180, seats[0]["freshness"] as? String == "fresh" else { fail("peer seats: \(listed)") }

let result = call(au_v2_peek, ["now": now, "seatKey": seat, "product": "claude", "peerRoots": [peer.path]])
guard let windows = (result["snapshot"] as? Object)?["windows"] as? [Object], windows.count == 2 else { fail("peek: \(result)") }
let week = windows[1]
guard windows[0]["level"] as? String == "crimson", week["level"] as? String == "amber" else { fail("levels: \(windows)") }
guard let pace = week["pace"] as? Object, pace["verdict"] as? String == "ahead",
      let elapsed = pace["elapsed"] as? Double, abs(elapsed - 42.857) < 0.001 else { fail("pace: \(week)") }
guard let blocker = result["blocker"] as? Object, blocker["window"] as? String == "five_hour",
      blocker["reason"] as? String == "full", blocker["resetsAt"] as? String == "2026-12-23T11:00:00Z" else { fail("blocker: \(result)") }

let lock = call(au_v2_lock_path, ["seatKey": seat, "product": "claude"])
guard let path = lock["path"] as? String, let directory = lock["directory"] as? String,
      path == directory + "/anthropic.s-9de432187002a1d3.claude.lock" else { fail("lock path: \(lock)") }
// where this process's own confstr says, not where $TMPDIR may point
var name = [CChar](repeating: 0, count: 1024)
guard confstr(_CS_DARWIN_USER_TEMP_DIR, &name, name.count) > 1,
      path.hasPrefix(name.withUnsafeBufferPointer { String(cString: $0.baseAddress!) }) else { fail("lock path: \(lock)") }
print("smoke (Swift, the exchange): ok")
