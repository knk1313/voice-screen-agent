import AppKit
import CoreAudio
import VoiceScreenAgentCore

/// いまマイクを使っている、ほかのプロセス。CoreAudio に尋ねるだけで、音は読まない（許可もいらない）
@available(macOS 26.0, *)
enum MicrophoneUsers {
    /// マイクを使っているアプリの名前。なければ空。CoreAudio が答えなければ nil
    static func current() -> [String]? {
        guard let processes = processObjects() else { return nil }
        let mine = ProcessInfo.processInfo.processIdentifier
        var names: [String] = []
        for process in processes {
            var running: UInt32 = 0
            var pid: pid_t = 0
            // 調べている間に終わったプロセスは読めない
            guard read(process, kAudioProcessPropertyIsRunningInput, into: &running), running != 0,
                  read(process, kAudioProcessPropertyPID, into: &pid), pid != mine else { continue }
            let id = bundleID(of: process)
            if MicrophoneUsage.isAlwaysListening(bundleID: id) { continue }
            names.append(NSRunningApplication(processIdentifier: pid)?.localizedName
                ?? (id.isEmpty ? "ほかのアプリ" : id))
        }
        return names.sorted()
    }

    private static func bundleID(of process: AudioObjectID) -> String {
        var where_ = address(kAudioProcessPropertyBundleID)
        var size = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
        var value: Unmanaged<CFString>?
        guard AudioObjectGetPropertyData(process, &where_, 0, nil, &size, &value) == noErr, let value else { return "" }
        return value.takeRetainedValue() as String
    }

    private static func address(_ selector: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress(mSelector: selector, mScope: kAudioObjectPropertyScopeGlobal,
                                   mElement: kAudioObjectPropertyElementMain)
    }

    private static func processObjects() -> [AudioObjectID]? {
        let system = AudioObjectID(kAudioObjectSystemObject)
        var where_ = address(kAudioHardwarePropertyProcessObjectList)
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(system, &where_, 0, nil, &size) == noErr else { return nil }
        guard size > 0 else { return [] }
        var objects = [AudioObjectID](repeating: 0, count: Int(size) / MemoryLayout<AudioObjectID>.size)
        guard AudioObjectGetPropertyData(system, &where_, 0, nil, &size, &objects) == noErr else { return nil }
        return Array(objects.prefix(Int(size) / MemoryLayout<AudioObjectID>.size))
    }

    private static func read<T: BitwiseCopyable>(_ object: AudioObjectID, _ selector: AudioObjectPropertySelector,
                                                 into value: inout T) -> Bool {
        var where_ = address(selector)
        var size = UInt32(MemoryLayout<T>.size)
        return AudioObjectGetPropertyData(object, &where_, 0, nil, &size, &value) == noErr
    }
}
