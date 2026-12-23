import AppKit
import CoreAudio

/// いまマイクを使っている、ほかのプロセス。CoreAudio に尋ねるだけで、音は読まない（許可もいらない）
@available(macOS 26.0, *)
enum MicrophoneUsers {
    static func current() -> Set<Int32> {
        let mine = ProcessInfo.processInfo.processIdentifier
        var found: Set<Int32> = []
        for process in processObjects() {
            var running: UInt32 = 0
            var pid: pid_t = 0
            guard read(process, kAudioProcessPropertyIsRunningInput, into: &running), running != 0,
                  read(process, kAudioProcessPropertyPID, into: &pid), pid != mine else { continue }
            found.insert(pid)
        }
        return found
    }

    /// 画面に出す名前
    static func name(of pid: Int32) -> String {
        NSRunningApplication(processIdentifier: pid)?.localizedName ?? "ほかのアプリ"
    }

    private static func address(_ selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress(mSelector: selector, mScope: kAudioObjectPropertyScopeGlobal,
                                   mElement: kAudioObjectPropertyElementMain)
    }

    private static func processObjects() -> [AudioObjectID] {
        let system = AudioObjectID(kAudioObjectSystemObject)
        var where_ = address(kAudioHardwarePropertyProcessObjectList)
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(system, &where_, 0, nil, &size) == noErr, size > 0 else { return [] }
        var objects = [AudioObjectID](repeating: 0, count: Int(size) / MemoryLayout<AudioObjectID>.size)
        guard AudioObjectGetPropertyData(system, &where_, 0, nil, &size, &objects) == noErr else { return [] }
        return Array(objects.prefix(Int(size) / MemoryLayout<AudioObjectID>.size))
    }

    private static func read<T: BitwiseCopyable>(_ object: AudioObjectID, _ selector: AudioObjectPropertySelector,
                                                 into value: inout T) -> Bool {
        var where_ = address(selector)
        var size = UInt32(MemoryLayout<T>.size)
        return AudioObjectGetPropertyData(object, &where_, 0, nil, &size, &value) == noErr
    }
}
