import AnixCore
import SwiftUI

struct ContentView: View {
    private let status = AnixCore.runtimeStatus

    var body: some View {
        VStack(spacing: 12) {
            Text("anix")
                .font(.largeTitle.bold())
            Text(status.summary)
                .foregroundStyle(.secondary)
        }
        .padding()
    }
}

#Preview {
    ContentView()
}
