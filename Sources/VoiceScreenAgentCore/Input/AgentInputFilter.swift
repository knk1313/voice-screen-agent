import Foundation

/// エージェント（サーバー）が送った入力を見分ける。パネルは、エージェントのキー入力やクリックを受けない。
///
/// 送り元のプロセスID（`eventSourceUnixProcessID`）は、`NSEvent.cgEvent` で保たれるか確かめられていない。
/// そこで、エージェントが送るすべての入力に付ける印（`kCGEventSourceUserData`）を主に見る。
public enum AgentInputFilter {
    /// エージェントが送る入力の `kCGEventSourceUserData` の値。
    ///
    /// `crates/macos/src/lib.rs` の `AGENT_TAG`（`0x05C7_D1FE`）と同じ値にしておくこと。
    /// あちらを変えたら、ここも変える
    public static let agentTag: Int64 = 0x05C7_D1FE

    /// 入力を捨てるか。
    ///
    /// - Parameters:
    ///   - userData: 入力の `kCGEventSourceUserData`。読めなければ nil
    ///   - sourcePID: 入力の `eventSourceUnixProcessID`。読めなければ nil
    ///   - blockedPID: サーバーのプロセスID。動いていなければ nil
    public static func shouldDrop(userData: Int64?, sourcePID: Int64?, blockedPID: Int32?) -> Bool {
        if let userData, userData == agentTag {
            return true
        }
        // 予備の条件。0 以下のプロセスIDは比べない（システムが作った入力が 0 のことがある）
        if let blockedPID, blockedPID > 0, let sourcePID, sourcePID == Int64(blockedPID) {
            return true
        }
        return false
    }
}
