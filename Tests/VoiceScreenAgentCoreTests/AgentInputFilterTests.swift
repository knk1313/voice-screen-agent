import Testing
@testable import VoiceScreenAgentCore

/// パネルが捨てる入力（エージェントが送った入力）の判定のテスト
struct AgentInputFilterTests {
    @Test func 印はRustのAGENT_TAGと同じ値() {
        // crates/macos/src/lib.rs の AGENT_TAG
        #expect(AgentInputFilter.agentTag == 0x05C7_D1FE)
    }

    @Test func 印のある入力を捨てる() {
        #expect(AgentInputFilter.shouldDrop(userData: AgentInputFilter.agentTag, sourcePID: 0, blockedPID: nil))
        // サーバーが動いていなくても、送り元のプロセスIDが違っても、印で捨てる
        #expect(AgentInputFilter.shouldDrop(userData: 0x05C7_D1FE, sourcePID: 77, blockedPID: 4242))
    }

    @Test func 利用者の入力は通す() {
        #expect(!AgentInputFilter.shouldDrop(userData: 0, sourcePID: 0, blockedPID: 4242))
        #expect(!AgentInputFilter.shouldDrop(userData: nil, sourcePID: nil, blockedPID: nil))
        #expect(!AgentInputFilter.shouldDrop(userData: 0x05C7_D1FF, sourcePID: 77, blockedPID: 4242))
    }

    @Test func 送り元のプロセスIDは予備に見る() {
        #expect(AgentInputFilter.shouldDrop(userData: 0, sourcePID: 4242, blockedPID: 4242))
        // 0 以下のプロセスIDは比べない
        #expect(!AgentInputFilter.shouldDrop(userData: 0, sourcePID: 0, blockedPID: 0))
        #expect(!AgentInputFilter.shouldDrop(userData: 0, sourcePID: -1, blockedPID: -1))
    }
}
