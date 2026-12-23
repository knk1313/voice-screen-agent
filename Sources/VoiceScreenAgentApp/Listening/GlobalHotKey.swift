import Carbon.HIToolbox
import Foundation

/// どのアプリが前面でも効くキー（⌥⇧Space）。ほかのキー入力は読まないので、許可はいらない
@MainActor
final class GlobalHotKey {
    static let display = "⌥⇧Space"

    private let action: () -> Void
    private var hotKey: EventHotKeyRef?
    private var handler: EventHandlerRef?

    init(action: @escaping () -> Void) {
        self.action = action
    }

    /// 登録できたら true（ほかのアプリが同じキーを使っていると false）
    @discardableResult
    func register() -> Bool {
        var spec = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        InstallEventHandler(GetApplicationEventTarget(), { _, _, context in
            guard let context else { return OSStatus(eventNotHandledErr) }
            let me = Unmanaged<GlobalHotKey>.fromOpaque(context).takeUnretainedValue()
            MainActor.assumeIsolated { me.action() }
            return noErr
        }, 1, &spec, Unmanaged.passUnretained(self).toOpaque(), &handler)
        // 'VSAg'
        let id = EventHotKeyID(signature: 0x5653_4167, id: 1)
        return RegisterEventHotKey(UInt32(kVK_Space), UInt32(optionKey | shiftKey), id,
                                   GetApplicationEventTarget(), 0, &hotKey) == noErr
    }
}
