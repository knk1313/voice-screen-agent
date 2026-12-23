import AppKit
import SwiftUI
import VoiceScreenAgentCore

/// マイクが開いている間、画面の下に出し続ける小さな表示。クリックを通し、エージェントのスクリーンショットには写らない
@MainActor
final class ListeningPillController {
    private static let size = CGSize(width: 640, height: 44)
    private let model = ListeningPillModel()
    private var panel: OverlayPanel?
    private var hideTask: Task<Void, Never>?

    func update(_ phase: ListeningPhase) {
        hideTask?.cancel()
        hideTask = nil
        guard phase != .off else {
            panel?.orderOut(nil)
            return
        }
        model.phase = phase
        let panel = self.panel ?? make()
        if let screen = NSScreen.main {
            let area = screen.visibleFrame
            panel.setFrameOrigin(NSPoint(x: area.midX - Self.size.width / 2, y: area.minY + 16))
        }
        panel.orderFrontRegardless()
        if case .failed = phase {
            hideTask = Task { [weak self] in
                try? await Task.sleep(for: .seconds(6))
                guard !Task.isCancelled else { return }
                self?.panel?.orderOut(nil)
            }
        }
    }

    private func make() -> OverlayPanel {
        let made = OverlayPanel.make(size: Self.size, level: .statusBar)
        made.contentView = NSHostingView(rootView: ListeningPillView(model: model))
        panel = made
        return made
    }
}

@MainActor
private final class ListeningPillModel: ObservableObject {
    @Published var phase: ListeningPhase = .off
}

private struct ListeningPillView: View {
    @ObservedObject var model: ListeningPillModel

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: symbol)
                .foregroundStyle(tint)
            Text(model.phase.line ?? "")
                .lineLimit(1)
                .foregroundStyle(.white)
        }
        .font(.system(size: 13, weight: .medium))
        .padding(.horizontal, 14)
        .padding(.vertical, 8)
        .background(Color.black.opacity(0.78), in: Capsule())
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var symbol: String {
        switch model.phase {
        case .off, .preparing, .listening: return "mic.fill"
        case .hearing: return "waveform"
        case let .heard(_, outcome):
            switch outcome {
            case .accepted: return "checkmark.circle.fill"
            case .ignored: return "ear"
            case .stopped: return "stop.circle.fill"
            case .failed: return "exclamationmark.triangle.fill"
            }
        case .paused: return "mic.slash.fill"
        case .failed: return "exclamationmark.triangle.fill"
        }
    }

    private var tint: Color {
        switch model.phase {
        case .listening, .hearing: return .red
        case .off, .preparing, .paused: return .white.opacity(0.7)
        case let .heard(_, outcome):
            switch outcome {
            case .accepted: return .green
            case .ignored, .stopped: return .white.opacity(0.7)
            case .failed: return .orange
            }
        case .failed: return .orange
        }
    }
}
