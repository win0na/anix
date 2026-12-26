import CoreGraphics
import CoreImage
import CoreImage.CIFilterBuiltins
import Foundation

/// Renders the device recovery payload as a scannable QR code.
///
/// The module scale is an integer so the code stays sharp when scaled by
/// SwiftUI, and a white quiet zone surrounds the modules.
public enum RecoveryQRCodeRenderer {
    public static let defaultSideLength = 220
    public static let quietZoneModules = 4

    public static func makeCGImage(
        payload: String,
        sideLength: Int = defaultSideLength
    ) -> CGImage? {
        let trimmed = payload.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let data = trimmed.data(using: .utf8) else {
            return nil
        }
        let target = min(max(sideLength, 64), 1024)
        let filter = CIFilter.qrCodeGenerator()
        filter.message = data
        filter.correctionLevel = "M"
        guard let output = filter.outputImage else { return nil }

        let extent = output.extent.integral
        guard extent.width > 0, extent.height > 0 else { return nil }
        let moduleSpan = max(extent.width, extent.height)
        let totalModules = moduleSpan + CGFloat(quietZoneModules * 2)
        let scale = floor(CGFloat(target) / totalModules)
        guard scale >= 1 else { return nil }

        let pixelSide = Int(totalModules * scale)
        let scaled = output.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
        let border = CGFloat(quietZoneModules) * scale
        let translated = scaled.transformed(
            by: CGAffineTransform(
                translationX: border - scaled.extent.minX,
                y: border - scaled.extent.minY
            )
        )
        let canvas = CGRect(x: 0, y: 0, width: pixelSide, height: pixelSide)
        let background = CIImage(color: CIColor(red: 1, green: 1, blue: 1, alpha: 1))
            .cropped(to: canvas)
        let composed = translated.composited(over: background).cropped(to: canvas)
        let context = CIContext()
        return context.createCGImage(composed, from: canvas)
    }
}
