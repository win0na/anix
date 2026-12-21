#if DEBUG
import CoreGraphics
import Foundation
import Testing
@testable import AnixShell

@Suite("Recovery QR code renderer")
struct RecoveryQRCodeTests {
    private func pixelData(_ image: CGImage) -> Data? {
        guard let data = image.dataProvider?.data else { return nil }
        return data as Data
    }

    @Test func rendersSquareImageForFixturePayload() {
        let image = RecoveryQRCodeRenderer.makeCGImage(payload: "anix-age:fixture-device-key")
        #expect(image != nil)
        guard let image else { return }
        #expect(image.width == image.height)
        #expect(image.width > 0)
        #expect(image.width <= RecoveryQRCodeRenderer.defaultSideLength)
        #expect(pixelData(image)?.isEmpty == false)
    }

    @Test func rejectsBlankPayloads() {
        #expect(RecoveryQRCodeRenderer.makeCGImage(payload: "") == nil)
        #expect(RecoveryQRCodeRenderer.makeCGImage(payload: "   \n\t ") == nil)
    }

    @Test func differentPayloadsProduceDifferentImages() {
        guard
            let first = RecoveryQRCodeRenderer.makeCGImage(payload: "anix-age:first"),
            let second = RecoveryQRCodeRenderer.makeCGImage(payload: "anix-age:second"),
            let firstData = pixelData(first),
            let secondData = pixelData(second)
        else {
            Issue.record("Expected QR images for both payloads")
            return
        }
        #expect(firstData != secondData)
    }

    @Test func trimsWhitespaceBeforeEncoding() {
        guard
            let exact = RecoveryQRCodeRenderer.makeCGImage(payload: "anix-age:fixture-device-key"),
            let padded = RecoveryQRCodeRenderer.makeCGImage(payload: "  anix-age:fixture-device-key\n"),
            let exactData = pixelData(exact),
            let paddedData = pixelData(padded)
        else {
            Issue.record("Expected QR images for padded payload")
            return
        }
        #expect(exactData == paddedData)
    }

    @Test func clampsOversizedSideLength() {
        guard let image = RecoveryQRCodeRenderer.makeCGImage(
            payload: "anix-age:fixture-device-key",
            sideLength: 100_000
        ) else {
            Issue.record("Expected QR image with clamped side length")
            return
        }
        #expect(image.width <= 1024)
        #expect(image.width == image.height)
    }
}
#endif
