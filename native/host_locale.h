#pragma once

/// The host's language and country, for every route the engine asks by
/// (`NativeLocaleJavaInterface`, `java.util.Locale`, `DeviceParams.country`,
/// `AConfiguration`). They must agree (#278).

#include <algorithm>
#include <cctype>
#include <cstdlib>
#include <string>

namespace cordial {

struct HostLocale {
    std::string language;  // "en"
    std::string country;   // "CA", or empty when the locale names none

    /// `en_CA`, as `java.util.Locale.toString` spells it.
    std::string tag() const { return country.empty() ? language : language + "_" + country; }
};

/// Split a POSIX locale name, `en_CA.UTF-8@variant`. A script between the two,
/// as in `zh_Hans_CN`, is passed over. Nothing usable, and the C
/// locale, is `en_US`: what Cordial has always answered there.
inline HostLocale parse_locale(const char* raw) {
    std::string name(raw ? raw : "");
    name.resize(std::min(name.find_first_of(".@"), name.size()));
    const size_t cut = std::min(name.find_first_of("_-"), name.size());
    HostLocale l{name.substr(0, cut), ""};

    const auto letters = [](const std::string& s) {
        return std::all_of(s.begin(), s.end(), [](unsigned char c) { return isascii(c) && isalpha(c); });
    };
    // Two or three letters is every language code there is, and it is what keeps
    // "C" and "POSIX" out.
    if (l.language.size() < 2 || l.language.size() > 3 || !letters(l.language)) {
        return {"en", "US"};
    }
    for (size_t at = cut; at < name.size() && l.country.empty();) {
        const size_t end = std::min(name.find_first_of("_-", at + 1), name.size());
        const std::string part = name.substr(at + 1, end - at - 1);
        if (part.size() == 2 && letters(part)) l.country = part;
        at = end;
    }
    for (auto& c : l.language) c = static_cast<char>(tolower(static_cast<unsigned char>(c)));
    for (auto& c : l.country) c = static_cast<char>(toupper(static_cast<unsigned char>(c)));
    return l;
}

/// Read once: the environment does not change under a running client.
inline const HostLocale& host_locale() {
    static const HostLocale l = [] {
        for (const char* name : {"LC_ALL", "LC_MESSAGES", "LANG"}) {
            const char* v = getenv(name);
            if (v && *v) return parse_locale(v);
        }
        return parse_locale(nullptr);
    }();
    return l;
}

} // namespace cordial
