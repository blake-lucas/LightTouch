#pragma once
#include "Base64.hpp"
namespace lt {
// A bounded upload to one of two fixed executable paths. The agent enforces
// sequential offsets and atomically renames the completed file. No shell/path
// supplied by the frontend is accepted.
inline std::string network_tool_chunk(const std::string &input, bool trust, std::string &body) {
    auto first = input.find(' '), second = input.find(' ', first == std::string::npos ? first : first + 1);
    require(first > 0 && first < 8 && second == first + 2, "Invalid network tool chunk");
    auto offset_text = input.substr(0, first);
    require(offset_text.find_first_not_of("0123456789") == std::string::npos &&
                (input[first + 1] == '0' || input[first + 1] == '1'), "Invalid network tool chunk");
    auto offset = std::stoul(offset_text);
    body = base64_decode(input.substr(second + 1));
    require(!body.empty() && body.size() <= 2048 && offset + body.size() <= 1024 * 1024,
            "Network tool exceeds upload limit");
    return std::to_string(offset) + " " + input[first + 1] + " 755 /tmp/lighttouch-" + (trust ? "ittrust" : "itproxy");
}

// The helper a network setup step runs. Other guests run the bundled helpers uploaded to /tmp (network_tool_chunk).
// The iPhone 5 (iOS 10) runs no armv6 code and lets the agent execute only what is on its read-only system volume, so
// its preparation puts armv7 copies in /usr/local/bin and says so in the lock; one prepared before that has neither.
inline const char *network_helper(const Json &lock, bool trust) {
    if (lock.at("board").string() != "n42ap")
        return trust ? "/tmp/lighttouch-ittrust" : "/tmp/lighttouch-itproxy";
    const Json *derived = lock.find("derived");
    const Json *tools = derived ? derived->find("network_tools") : nullptr;
    require(tools && tools->kind == Json::String && tools->string() == "system",
            "This iPhone 5 was prepared before LightTouch could connect it to the network. Prepare it again "
            "(Add a device) to use the network.",
            LT_UNSUPPORTED);
    return trust ? "/usr/local/bin/ltm-ittrust" : "/usr/local/bin/ltm-itproxy";
}
} // namespace lt
