#pragma once
#include <cstdint>
#include <memory>
#include <string>

// Shared host web backend. No Android/JNI/UI types. OpenSSL bridges legacy guest
// TLS to verified modern origin TLS; only the local listener is platform specific.
namespace lt::network {
enum class Mode { off, direct, archive };
struct Configuration {
    Mode mode = Mode::off;
    std::string archive_date = "20090909";
    bool local_network = false;
    static bool valid_date(const std::string &date);
};
struct Address {
    std::string scheme, host, path;
    unsigned port = 0;
    static Address parse(const std::string &url);
    std::string url() const;
};
// Same address policy for raw NAT and HTTP: host loopback never, private ranges
// only by explicit opt-in. Mapped/translated/NAT64 IPv4 is classified as IPv4.
bool public_address(const unsigned char *bytes, size_t count);
std::string archive_url(const std::string &target, const std::string &date);
std::string archive_redirect(const std::string &current, const std::string &location,
                             const std::string &date);

// Wi-Fi location: the guest tools point locationd's AppleLocationServer at the proxy (contrib/it-prefs in qemu-ios),
// so iOS asks it where the Wi-Fi access points it sees are, and every one is placed at this position. It is how a
// device without a GPS the emulator drives (the iPhone 4, the iPod touches, the iPad) finds where it is. Process-wide,
// the runtime's (lt_runtime_set_location); Apple Park at 30 m until set. Answered in every mode, Off included.
void set_wifi_location(double latitude, double longitude, double accuracy);
// How many location requests the guest has made since the process started (iOS asking where it is).
uint64_t wifi_location_requests();
// The answer to a POST of `request` (locationd's ALSLocationRequest, as PBRequester frames it) to /clls/wloc: one
// ALSLocationResponse placing every access point it names at the position. Throws on a malformed request.
std::string wifi_location_answer(const std::string &request);

// One connection serves one HTTP request (or one CONNECT and its HTTPS request).
// Count ingress before reading headers so a stalled guest is visible immediately.
struct Activity {
    uint64_t connections = 0, active = 0, completed = 0, failed = 0;
    std::string last_result;
    bool last_result_error = false;
    std::string summary() const;
};

class Proxy {
public:
    // directory is per-device private storage. CA keys never leave it. ca_directory
    // optionally supplies the host's roots (Android Conscrypt's certificate directory).
    Proxy(std::string directory, Configuration configuration, std::string ca_directory = "");
    ~Proxy();
    Proxy(const Proxy &) = delete;
    Proxy &operator=(const Proxy &) = delete;
    std::string certificate() const; // public DER for the guest trust store
    std::string fingerprint() const;
    // Applies to subsequently parsed requests, including new HTTPS tunnels.
    // In-flight work retains its snapshot. Never waits for upstream I/O.
    // A proxy constructed off has no TLS identity and cannot be enabled live (secure() is false): it answers only
    // locationd's Wi-Fi location requests, and a frontend replaces it when networking is turned on.
    void configure(Configuration configuration);
    bool secure() const;
    // AF_UNIX listener for libslirp's per-connection guestfwd (Windows 10 1803 and
    // later too). serve() also takes a socket a frontend accepted itself.
    void listen(const std::string &socket_path);
    void serve(std::intptr_t connected_socket); // borrows the socket
    std::string status() const;
    Activity activity() const;
private:
    struct State;
    std::unique_ptr<State> state;
};
} // namespace lt::network
