import SwiftUI
import AVFoundation

/// Embedded media player for audio/video jobs, mirroring the image
/// preview: sits at the top of the document preview. Video renders
/// through a hand-hosted AVPlayerLayer (NOT SwiftUI's VideoPlayer —
/// instantiating VideoPlayer in this SDK/stack fatally crashes in
/// _AVKit_SwiftUI generic-metadata initialization), with our own
/// compact transport controls shared with audio.
struct MediaPreviewView: View {
    let url: URL
    var isVideo: Bool = false

    @State private var player: AVPlayer?
    @State private var currentTime: Double = 0
    @State private var duration: Double = 0
    @State private var isPlaying = false
    @State private var failed = false
    @State private var scrubbing = false
    @State private var timeObserver: Any?

    var body: some View {
        Group {
            if failed {
                Label("Cannot play this file here", systemImage: "photo.badge.exclamationmark")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, alignment: .leading)
            } else if isVideo {
                VStack(spacing: 8) {
                    VideoLayerView(player: player)
                        .frame(height: 240)
                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
                    transportControls
                }
            } else {
                transportControls
            }
        }
        .task(id: url) {
            await load()
        }
        .onDisappear {
            player?.pause()
            if let timeObserver, let player {
                player.removeTimeObserver(timeObserver)
            }
            timeObserver = nil
            // Drop the player after its observer is gone, or the view
            // keeps the AVPlayer (and its decoded media) alive.
            player = nil
        }
    }

    private var transportControls: some View {
        HStack(spacing: 12) {
            Button {
                togglePlay()
            } label: {
                Image(systemName: isPlaying ? "pause.circle.fill" : "play.circle.fill")
                    .font(.system(size: 26))
            }
            .buttonStyle(.plain)
            .help(isPlaying ? "Pause" : "Play")

            Slider(
                value: $currentTime,
                in: 0...max(duration, 0.1),
                onEditingChanged: { editing in
                    scrubbing = editing
                    if !editing { seek() }
                }
            )
            .frame(maxWidth: .infinity)
            .disabled(duration == 0)

            Text("\(Self.format(currentTime)) / \(Self.format(duration))")
                .font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .padding(.vertical, 4)
    }

    private func load() async {
        // The view may have disappeared (or the URL changed) before
        // this task ran; don't create a player nobody will tear down.
        guard !Task.isCancelled else { return }
        // Tear down the previous player first: a periodic time
        // observer must be removed before its player deallocates
        // (leaked observer + assert risk on URL change).
        if let timeObserver, let oldPlayer = player {
            oldPlayer.pause()
            oldPlayer.removeTimeObserver(timeObserver)
        }
        timeObserver = nil
        let newPlayer = AVPlayer(url: url)
        // Creating the player is synchronous but the task may have been
        // cancelled (view gone, URL changed): don't install an observer
        // or publish a player nobody will tear down.
        guard !Task.isCancelled else { return }
        player = newPlayer
        failed = false
        currentTime = 0
        duration = 0
        isPlaying = false

        let observer = newPlayer.addPeriodicTimeObserver(
            forInterval: CMTime(seconds: 0.5, preferredTimescale: 600),
            queue: .main
        ) { [weak newPlayer] time in
            // Observer queue is .main, so we're on the main actor.
            MainActor.assumeIsolated {
                // Leave the thumb where the user dragged it while the
                // slider is being scrubbed.
                if !scrubbing {
                    currentTime = time.seconds.isFinite ? time.seconds : 0
                }
                isPlaying = newPlayer?.timeControlStatus == .playing
                if let d = newPlayer?.currentItem?.duration.seconds, d.isFinite, d > 0 {
                    duration = d
                }
            }
        }
        timeObserver = observer

        if let item = newPlayer.currentItem {
            let d = item.duration.seconds
            duration = d.isFinite ? d : 0
            if newPlayer.status == .failed {
                failed = true
            }
        }
    }

    private func togglePlay() {
        guard let player else { return }
        if player.timeControlStatus == .playing {
            player.pause()
            isPlaying = false
        } else {
            player.play()
            isPlaying = true
        }
    }

    private func seek() {
        player?.seek(to: CMTime(seconds: currentTime, preferredTimescale: 600))
    }

    private static func format(_ seconds: Double) -> String {
        guard seconds.isFinite, seconds >= 0 else { return "0:00" }
        let total = Int(seconds)
        return String(format: "%d:%02d", total / 60, total % 60)
    }
}

#if os(macOS)
/// AVPlayerLayer hosted in an NSView (avoids SwiftUI VideoPlayer,
/// whose generic metadata initialization fatally crashes in this SDK).
struct VideoLayerView: NSViewRepresentable {
    let player: AVPlayer?

    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        // Assign the player layer before turning on layer backing: once
        // wantsLayer creates a backing layer, replacing it is too late.
        let layer = AVPlayerLayer(player: player)
        layer.videoGravity = .resizeAspect
        layer.autoresizingMask = [.layerWidthSizable, .layerHeightSizable]
        view.layer = layer
        view.wantsLayer = true
        layer.frame = view.bounds
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        guard let layer = nsView.layer as? AVPlayerLayer else { return }
        layer.player = player
        layer.frame = nsView.bounds
    }
}
#else
final class PlayerUIView: UIView {
    override static var layerClass: AnyClass { AVPlayerLayer.self }
    /// layerClass guarantees the type, but a preview must never crash
    /// on a cast, so keep it optional.
    var playerLayer: AVPlayerLayer? { layer as? AVPlayerLayer }
}

/// AVPlayerLayer hosted in a UIView (avoids SwiftUI VideoPlayer).
struct VideoLayerView: UIViewRepresentable {
    let player: AVPlayer?

    func makeUIView(context: Context) -> PlayerUIView {
        let view = PlayerUIView()
        view.playerLayer?.player = player
        view.playerLayer?.videoGravity = .resizeAspect
        return view
    }

    func updateUIView(_ uiView: PlayerUIView, context: Context) {
        uiView.playerLayer?.player = player
    }
}
#endif
