import AnixShell
import SwiftUI
import UIKit

/// Displays a recovery payload as a QR code, or a clear unavailable state.
struct RecoveryQRCodeView: View {
    let payload: String

    var body: some View {
        if let image = RecoveryQRCodeRenderer.makeCGImage(payload: payload) {
            Image(uiImage: UIImage(cgImage: image))
                .interpolation(.none)
                .resizable()
                .scaledToFit()
                .accessibilityLabel("Recovery QR code")
                .accessibilityIdentifier("recovery-qr-code")
        } else {
            VStack(spacing: 8) {
                Image(systemName: "qrcode")
                    .resizable()
                    .scaledToFit()
                    .frame(maxWidth: 72, maxHeight: 72)
                    .foregroundStyle(.secondary)
                Text("QR code unavailable")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .padding(12)
            .accessibilityElement(children: .combine)
            .accessibilityLabel("Recovery QR code unavailable")
            .accessibilityIdentifier("recovery-qr-code-unavailable")
        }
    }
}
