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
guard let v = au_reader_view(reader, 1800000001) else { fail("au_reader_view NULL") }
let view = String(cString: v); au_free(v)
guard view.contains("\"stateKind\":\"idle\""), view.contains("\"inFlight\":true") else { fail("reader view: \(view)") }
guard view.contains("\"kept\":null"), view.contains("\"loginEmail\":null"), view.contains("\"lastLoginRead\":null"),
      view.contains("\"loginRejected\":false"), view.contains("\"rewriteDue\":false") else { fail("reader view's sign-in members: \(view)") }
au_reader_free(reader)
var timedError: UnsafeMutablePointer<CChar>? = nil
guard let timed = au_reader_new("{\"firstFetch\": 1800000000, \"timing\": {\"signInRetry\": 5}}", &timedError), timedError == nil else { fail("au_reader_new with a timing") }
guard let tv = au_reader_view(timed, 1800000000) else { fail("au_reader_view NULL") }
let timedView = String(cString: tv); au_free(tv)
guard timedView.contains("\"signInRetry\":5.0"), timedView.contains("\"keptSignInRetry\":600.0") else { fail("reader view's timing: \(timedView)") }
au_reader_free(timed)

// ---- the reference transport: the host's own URLSession ---------------------------------------
//
// This is how a Swift host supplies the network (`AuHost.http`): system proxies, PAC files and
// the user's own certificate authorities all apply, because it is URLSession that connects.
// The callback runs on the thread that called `au_claude_read` and must answer before it
// returns, so it waits on a semaphore: call `au_claude_read` off the main thread.

/// The origin of a URL for the redirect rule: scheme, host and port (https defaults to 443).
func origin(_ url: URL?) -> String? {
    guard let url, let host = url.host?.lowercased() else { return nil }
    return "\(url.scheme ?? "")://\(host):\(url.port ?? 443)"
}

/// What one request collects while it runs, and hands to the waiting thread.
final class Reply: @unchecked Sendable {
    let done = DispatchSemaphore(value: 0)
    let maxBody: Int
    var data = Data()
    var response: URLResponse?
    var error: Error?
    var truncated = false       // the body reached max_body: the task was stopped, not failed
    var timedOut = false        // the whole-request limit passed
    init(maxBody: Int) { self.maxBody = maxBody }
}

/// The session's delegate: collects each reply, stops a body at `max_body` while it streams,
/// and follows a redirect only to https on the same host AND port (the token goes nowhere
/// else). Any other redirect is not followed and its own reply (the 3xx) is what the library
/// is given.
final class UsageHttp: NSObject, URLSessionDataDelegate, @unchecked Sendable {
    private var session: URLSession!
    private var replies: [Int: Reply] = [:]
    private let lock = NSLock()

    init(configuration: URLSessionConfiguration = .ephemeral) {
        super.init()
        // a backstop: the request's own limit (`timeout_secs`, the whole request) is enforced
        // per call below, since a session's resource timeout cannot change per request
        configuration.timeoutIntervalForResource = 120
        session = URLSession(configuration: configuration, delegate: self, delegateQueue: nil)
    }

    private func reply(_ task: URLSessionTask) -> Reply? {
        lock.lock(); defer { lock.unlock() }
        return replies[task.taskIdentifier]
    }

    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse,
                    newRequest request: URLRequest,
                    completionHandler: @escaping (URLRequest?) -> Void) {
        if let to = request.url, to.scheme == "https",
           origin(to) == origin(task.originalRequest?.url) {
            completionHandler(request)
        } else {
            completionHandler(nil)
        }
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask,
                    didReceive response: URLResponse,
                    completionHandler: @escaping (URLSession.ResponseDisposition) -> Void) {
        reply(dataTask)?.response = response
        completionHandler(.allow)
    }

    func urlSession(_ session: URLSession, dataTask: URLSessionDataTask, didReceive data: Data) {
        guard let r = reply(dataTask) else { return }
        r.data.append(data.prefix(max(0, r.maxBody - r.data.count)))
        if r.data.count >= r.maxBody && data.count > 0 && !r.truncated {
            // read no more than max_body: stop the transfer here
            r.truncated = true
            dataTask.cancel()
        }
    }

    func urlSession(_ session: URLSession, task: URLSessionTask, didCompleteWithError error: Error?) {
        guard let r = reply(task) else { return }
        r.error = error
        r.done.signal()
    }

    func get(_ req: UnsafePointer<AuHttpRequest>, _ sink: OpaquePointer?) {
        let r = req.pointee
        guard let url = URL(string: String(cString: r.url)), url.scheme == "https" else {
            au_http_fail(sink, 2, "not an https url"); return
        }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData,
                                 timeoutInterval: r.timeout_secs)
        var p = r.headers                                    // name, value, name, value, ..., NULL
        while let name = p?.pointee, let value = p?.advanced(by: 1).pointee {
            request.setValue(String(cString: value), forHTTPHeaderField: String(cString: name))
            p = p?.advanced(by: 2)
        }
        if let bearer = r.bearer {                           // valid only in this callback
            request.setValue("Bearer " + String(cString: bearer), forHTTPHeaderField: "Authorization")
        }
        let reply = Reply(maxBody: r.max_body)
        let task = session.dataTask(with: request)
        lock.lock(); replies[task.taskIdentifier] = reply; lock.unlock()
        // the whole request, not only the time between bytes
        let limit = DispatchWorkItem { reply.timedOut = true; task.cancel() }
        DispatchQueue.global().asyncAfter(deadline: .now() + r.timeout_secs, execute: limit)
        task.resume()
        reply.done.wait()                                    // never on the main thread
        limit.cancel()
        lock.lock(); replies[task.taskIdentifier] = nil; lock.unlock()

        if reply.timedOut {
            au_http_fail(sink, 1, nil); return               // timed out
        }
        if let error = reply.error, !(reply.truncated && (error as? URLError)?.code == .cancelled) {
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
        reply.data.withUnsafeBytes { raw in
            au_http_respond(sink, Int32(http.statusCode), raw.bindMemory(to: UInt8.self).baseAddress, reply.data.count)
        }
    }
}

// ---- canned replies, so the smoke test needs no network ----------------------------------------

final class Canned: URLProtocol, @unchecked Sendable {
    nonisolated(unsafe) static var lastAuthorization: String?
    nonisolated(unsafe) static var lost = false
    nonisolated(unsafe) static var huge = false
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        Canned.lastAuthorization = request.value(forHTTPHeaderField: "Authorization")
        if Canned.lost {
            client?.urlProtocol(self, didFailWithError: URLError(.networkConnectionLost)); return
        }
        if Canned.huge {                                     // 3 MiB, in chunks, past max_body
            let response = HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: nil)!
            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            for _ in 0..<6 { client?.urlProtocol(self, didLoad: Data(repeating: 0x20, count: 512 * 1024)) }
            client?.urlProtocolDidFinishLoading(self)
            return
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

// a reply past max_body is cut where it streams, and the library is told so (no crash, no
// unbounded buffer)
Canned.huge = true
let huge = readOffMain("{\"now\": 1800000000}")
guard huge.contains("\"outcome\":\"unexpectedReply\"") else { fail("a body past max_body: \(huge)") }
Canned.huge = false

// a redirect is followed only to the same https origin: host AND port
guard origin(URL(string: "https://example.com/a")) == origin(URL(string: "https://example.com:443/b")),
      origin(URL(string: "https://example.com/a")) != origin(URL(string: "https://example.com:8443/a")),
      origin(URL(string: "https://example.com/a")) != origin(URL(string: "http://example.com/a")) else { fail("origin()") }

// a host with no transport: the library has none of its own
auHost.http = nil
let none = readOffMain("{\"now\": 1800000000}")
guard none.contains("\"kind\":\"noTransport\"") else { fail("noTransport: \(none)") }
print("smoke (Swift): ok")
