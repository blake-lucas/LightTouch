#pragma once
// The media import's guest operations (Music, Videos, Saved Photos): the two helpers' uploads to fixed paths, the
// staging folders' owner, and the helpers' runs. Media and metadata are staged over AFC under
// /var/mobile/Media/LightTouch/<staging id>/; only a staging ID (a UUID) reaches these, never a path or a shell.
#include "Base64.hpp"
#include <string>
#include <vector>
namespace lt {
inline bool media_staging_id(const std::string &id) {
    if (id.size() != 36)
        return false;
    for (size_t i = 0; i < id.size(); i++) {
        bool dash = i == 8 || i == 13 || i == 18 || i == 23;
        char c = id[i];
        if (dash ? c != '-' : !((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f')))
            return false;
    }
    return true;
}
// "offset final base64" to /tmp/lighttouch-itmedia or -itphoto, as network_tool_chunk does for the network helpers.
inline std::string media_helper_chunk(const std::string &input, bool photo, std::string &body) {
    auto first = input.find(' '), second = input.find(' ', first == std::string::npos ? first : first + 1);
    require(first > 0 && first < 8 && second == first + 2, "Invalid media helper chunk");
    auto offset_text = input.substr(0, first);
    require(offset_text.find_first_not_of("0123456789") == std::string::npos &&
                (input[first + 1] == '0' || input[first + 1] == '1'),
            "Invalid media helper chunk");
    auto offset = std::stoul(offset_text);
    body = base64_decode(input.substr(second + 1));
    require(!body.empty() && body.size() <= 2048 && offset + body.size() <= 1024 * 1024,
            "Media helper exceeds upload limit");
    return std::to_string(offset) + " " + input[first + 1] + " 755 /tmp/lighttouch-" + (photo ? "itphoto" : "itmedia");
}
// "" (the LightTouch folder) or a staging ID: the agent's chown arguments making it mobile's, as the helpers need.
inline std::string media_owner(const std::string &input) {
    require(input.empty() || media_staging_id(input), "Invalid media staging ID");
    return "501 501 /var/mobile/Media/LightTouch" + (input.empty() ? "" : "/" + input);
}
// "music <id>" (a song or movie: metadata.plist beside it says which) or "photo <id>": the helper's argv, NUL-ended.
inline std::string media_import(const std::string &input) {
    auto space = input.find(' ');
    require(space != std::string::npos, "Invalid media import");
    auto kind = input.substr(0, space), id = input.substr(space + 1);
    require((kind == "music" || kind == "photo") && media_staging_id(id), "Invalid media import");
    std::vector<std::string> args =
        kind == "photo" ? std::vector<std::string>{"/tmp/lighttouch-itphoto", id}
                        : std::vector<std::string>{"/tmp/lighttouch-itmedia",
                                                   "/var/mobile/Media/LightTouch/" + id + "/metadata.plist", id};
    std::string body;
    for (const auto &arg : args) {
        body += arg;
        body += '\0';
    }
    return body;
}
} // namespace lt
