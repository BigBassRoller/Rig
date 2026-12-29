#include <ableton/Link.hpp>

#include <chrono>
#include <cstdint>

struct BbrLink {
    ableton::Link link;
    explicit BbrLink(double bpm) : link(bpm) {}
};

struct BbrLinkState {
    double tempo;
    double beat;
    double phase;
    int playing;
};

extern "C" {

BbrLink* bbr_link_create(double bpm) { return new BbrLink(bpm); }

void bbr_link_destroy(BbrLink* l) { delete l; }

void bbr_link_enable(BbrLink* l, int on) { l->link.enable(on != 0); }

void bbr_link_enable_start_stop(BbrLink* l, int on) { l->link.enableStartStopSync(on != 0); }

int bbr_link_enabled(BbrLink* l) { return l->link.isEnabled() ? 1 : 0; }

std::uint32_t bbr_link_peers(BbrLink* l) { return static_cast<std::uint32_t>(l->link.numPeers()); }

std::int64_t bbr_link_now(BbrLink* l) { return static_cast<std::int64_t>(l->link.clock().micros().count()); }

void bbr_link_capture(BbrLink* l, double quantum, std::int64_t hostMicros, BbrLinkState* out) {
    const auto s = l->link.captureAudioSessionState();
    const auto t = std::chrono::microseconds(hostMicros);
    out->tempo = s.tempo();
    out->beat = s.beatAtTime(t, quantum);
    out->phase = s.phaseAtTime(t, quantum);
    out->playing = s.isPlaying() ? 1 : 0;
}

void bbr_link_set_tempo(BbrLink* l, double bpm, std::int64_t hostMicros) {
    auto s = l->link.captureAudioSessionState();
    s.setTempo(bpm, std::chrono::microseconds(hostMicros));
    l->link.commitAudioSessionState(s);
}

void bbr_link_set_playing(BbrLink* l, int playing, std::int64_t hostMicros) {
    auto s = l->link.captureAudioSessionState();
    s.setIsPlaying(playing != 0, std::chrono::microseconds(hostMicros));
    l->link.commitAudioSessionState(s);
}

}
