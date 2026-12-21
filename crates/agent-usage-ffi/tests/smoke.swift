// Smoke test of `import AgentUsage` from Swift (the module map in dist/mac).
import AgentUsage
import Foundation

func fail(_ s: String) -> Never { FileHandle.standardError.write(Data(("FAIL: " + s + "\n").utf8)); exit(1) }

print("agent-usage", String(cString: au_version()))

guard let p = au_eval("limit.full", "{\"percent\": 99.5, \"mode\": \"display\"}") else { fail("au_eval returned NULL") }
let eval = String(cString: p); au_free(p)
guard eval.contains("\"rounded100\":true") else { fail("limit.full: \(eval)") }

// the credential callback, from Swift: the host answers, the library never reads a credential
final class Box { var asked = 0 }
let box = Box()
let cb: AuCredentialCb = { ctx, sink in
    Unmanaged<Box>.fromOpaque(ctx!).takeUnretainedValue().asked += 1
    "not-a-real-token".withCString { au_credential_provide(sink, 1, $0, nil, .nan, nil) }   // status 1: no sign-in
}
guard let q = au_claude_read("{\"now\": 1800000000}", cb, Unmanaged.passUnretained(box).toOpaque()) else { fail("au_claude_read NULL") }
let read = String(cString: q); au_free(q)
guard read.contains("\"outcome\":\"noSignIn\""), box.asked == 1 else { fail("claude_read: \(read)") }
guard !read.contains("not-a-real-token") else { fail("a token is in a result") }
print("smoke (Swift): ok")
