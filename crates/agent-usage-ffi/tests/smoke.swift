// Smoke test of `import AgentUsage` from Swift (the module map in dist/mac).
import AgentUsage
import Foundation

func fail(_ s: String) -> Never { FileHandle.standardError.write(Data(("FAIL: " + s + "\n").utf8)); exit(1) }

print("agent-usage", String(cString: au_version()))

guard let p = au_eval("limit.full", "{\"percent\": 99.5, \"mode\": \"display\", \"now\": 1800000000}") else { fail("au_eval returned NULL") }
let eval = String(cString: p); au_free(p)
guard eval.contains("\"rounded100\":true") else { fail("limit.full: \(eval)") }

// the reader as a handle: events in, actions out
var readerError: UnsafeMutablePointer<CChar>? = nil
guard let reader = au_reader_new("{\"firstFetch\": 1800000000}", &readerError), readerError == nil else { fail("au_reader_new") }
guard let h = au_reader_handle(reader, "{\"event\": \"tick\", \"now\": 1800000000, \"statusLine\": null, \"folderThere\": true}") else { fail("au_reader_handle NULL") }
let step = String(cString: h); au_free(h)
guard step.contains("\"action\":\"readSignIn\"") else { fail("reader tick: \(step)") }
au_reader_free(reader)

// ---- the reference transport: the host's own URLSession ---------------------------------------
//
// This is how a Swift host supplies the network (`AuHost.http`): system proxies, PAC files and
// the user's own certificate authorities all apply, because it is URLSession that connects.
// The callback runs on the thread that called `au_claude_read` and must answer before it
// returns, so it waits on a semaphore: call `au_claude_read` off the main thread.

/// Follows a redirect only to https on the same host: the token goes nowhere else. Any other
/// redirect is not followed and its own reply (the 3xx) is what the library is given.
final class SameHostRedirects: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest,
                    completionHandler: @escaping (URLRequest?) -> Void) {
        if let to = request.url, to.scheme == "https", to.host == task.originalRequest?.url?.host {
            completionHandler(request)
        } else {
            completionHandler(nil)
        }
    }
}

/// What the data task hands back to the waiting thread.
final class Reply: @unchecked Sendable {
    var data: Data?
    var response: URLResponse?
    var error: Error?
}

final class UsageHttp {
    let session: URLSession
    init(configuration: URLSessionConfiguration = .ephemeral) {
        session = URLSession(configuration: configuration, delegate: SameHostRedirects(), delegateQueue: nil)
    }

    func get(_ req: UnsafePointer<AuHttpRequest>, _ sink: OpaquePointer?) {
        let r = req.pointee
        guard let url = URL(string: String(cString: r.url)), url.scheme == "https" else {
            au_http_fail(sink, 2, "not an https url"); return
        }
        var request = URLRequest(url: url, timeoutInterval: r.timeout_secs)
        var p = r.headers                                    // name, value, name, value, ..., NULL
        while let name = p?.pointee, let value = p?.advanced(by: 1).pointee {
            request.setValue(String(cString: value), forHTTPHeaderField: String(cString: name))
            p = p?.advanced(by: 2)
        }
        if let bearer = r.bearer {                           // valid only in this callback
            request.setValue("Bearer " + String(cString: bearer), forHTTPHeaderField: "Authorization")
        }
        let reply = Reply()
        let done = DispatchSemaphore(value: 0)
        session.dataTask(with: request) { data, response, error in
            reply.data = data; reply.response = response; reply.error = error
            done.signal()
        }.resume()
        done.wait()                                          // never on the main thread

        if let error = reply.error {
            switch (error as? URLError)?.code {
            case .notConnectedToInternet?, .networkConnectionLost?, .dataNotAllowed?:
                au_http_fail(sink, 0, nil)                   // offline
            case .timedOut?:
                au_http_fail(sink, 1, nil)                   // timed out
            default:
                au_http_fail(sink, 2, "network error")       // never the URL, a header or the token
            }
            return
        }
        guard let http = reply.response as? HTTPURLResponse else {
            au_http_fail(sink, 2, "not an http reply"); return
        }
        let body = (reply.data ?? Data()).prefix(r.max_body)
        body.withUnsafeBytes { raw in
            au_http_respond(sink, Int32(http.statusCode), raw.bindMemory(to: UInt8.self).baseAddress, body.count)
        }
    }
}

// ---- canned replies, so the smoke test needs no network ----------------------------------------

final class Canned: URLProtocol, @unchecked Sendable {
    nonisolated(unsafe) static var lastAuthorization: String?
    nonisolated(unsafe) static var lost = false
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        Canned.lastAuthorization = request.value(forHTTPHeaderField: "Authorization")
        if Canned.lost {
            client?.urlProtocol(self, didFailWithError: URLError(.networkConnectionLost)); return
        }
        let body = Data("{\"five_hour\": {\"utilization\": 41, \"resets_at\": \"2027-01-15T10:00:00Z\"}}".utf8)
        let response = HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: nil)!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: body)
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}

// the host's side of a call: the credential callback and the transport
final class Host { var asked = 0; let http: UsageHttp
    init(_ http: UsageHttp) { self.http = http } }
let configuration = URLSessionConfiguration.ephemeral
configuration.protocolClasses = [Canned.self]
let host = Host(UsageHttp(configuration: configuration))

let credential: AuCredentialCb = { ctx, sink in
    Unmanaged<Host>.fromOpaque(ctx!).takeUnretainedValue().asked += 1
    "sk-sample-token-not-real".withCString { au_credential_provide(sink, 0, $0, nil, .nan, nil) }
}
let transport: AuHttpCb = { ctx, req, sink in
    Unmanaged<Host>.fromOpaque(ctx!).takeUnretainedValue().http.get(req!, sink)
}
var auHost = AuHost(size: UInt32(MemoryLayout<AuHost>.size),
                    ctx: Unmanaged.passUnretained(host).toOpaque(),
                    credential: credential, http: transport)

/// One `au_claude_read`, off the main thread, as a host must call it.
func readOffMain(_ request: String) -> String {
    final class Out: @unchecked Sendable { var text = "" }
    let out = Out()
    let finished = DispatchSemaphore(value: 0)
    DispatchQueue.global().async {
        guard let q = au_claude_read(request, &auHost) else { fail("au_claude_read NULL") }
        out.text = String(cString: q); au_free(q)
        finished.signal()
    }
    finished.wait()
    return out.text
}

let read = readOffMain("{\"now\": 1800000000}")
guard read.contains("\"outcome\":\"ok\""), read.contains("\"fiveHour\":41"), host.asked == 1 else { fail("claude_read: \(read)") }
guard !read.contains("sk-sample") else { fail("a token is in a result") }
guard Canned.lastAuthorization == "Bearer sk-sample-token-not-real" else { fail("bearer: \(String(describing: Canned.lastAuthorization))") }

Canned.lost = true                                           // URLError.networkConnectionLost
let lost = readOffMain("{\"now\": 1800000000}")
guard lost.contains("\"outcome\":\"offline\"") else { fail("a lost connection is offline: \(lost)") }
Canned.lost = false

// a host with no transport: the library has none of its own
auHost.http = nil
let none = readOffMain("{\"now\": 1800000000}")
guard none.contains("\"kind\":\"noTransport\"") else { fail("noTransport: \(none)") }
print("smoke (Swift): ok")
