import CoreGraphics
import Foundation
import ImageIO

guard CommandLine.arguments.count == 2 else {
    FileHandle.standardError.write(Data("Usage: swift render_icon.swift <output_png_path>\n".utf8))
    exit(1)
}

let outputPath = CommandLine.arguments[1]
let canvasSize = 1024
let canvasSizeF = CGFloat(canvasSize)
// ~10% macOS HIG margin around the 824x824 squircle body inside 1024x1024.
let margin: CGFloat = 100.0
let scale = (canvasSizeF - 2.0 * margin) / 128.0

guard let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) else {
    FileHandle.standardError.write(Data("Failed to create sRGB color space\n".utf8))
    exit(1)
}

func srgb(_ hex: UInt32, alpha: CGFloat = 1.0) -> CGColor {
    let r = CGFloat((hex >> 16) & 0xFF) / 255.0
    let g = CGFloat((hex >> 8) & 0xFF) / 255.0
    let b = CGFloat(hex & 0xFF) / 255.0
    return CGColor(colorSpace: colorSpace, components: [r, g, b, alpha])!
}

guard let ctx = CGContext(
    data: nil,
    width: canvasSize,
    height: canvasSize,
    bitsPerComponent: 8,
    bytesPerRow: 0,
    space: colorSpace,
    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
) else {
    FileHandle.standardError.write(Data("Failed to create CGContext\n".utf8))
    exit(1)
}

ctx.clear(CGRect(x: 0, y: 0, width: canvasSizeF, height: canvasSizeF))
ctx.setShouldAntialias(true)
ctx.setAllowsAntialiasing(true)

// Flip Y to match SVG's top-left origin and map 0..128 viewBox into the padded icon area.
ctx.translateBy(x: 0, y: canvasSizeF)
ctx.scaleBy(x: 1, y: -1)
ctx.translateBy(x: margin, y: margin)
ctx.scaleBy(x: scale, y: scale)

// Outer rounded rect: width="128" height="128" rx="28" fill="#0e1015"
let outerRect = CGRect(x: 0, y: 0, width: 128, height: 128)
let outerPath = CGPath(roundedRect: outerRect, cornerWidth: 28, cornerHeight: 28, transform: nil)
ctx.setFillColor(srgb(0x0e1015))
ctx.addPath(outerPath)
ctx.fillPath()

// Inner bordered rounded rect: x="6" y="6" width="116" height="116" rx="22"
// fill="#171a22" stroke="#f8fafc" stroke-opacity="0.22" stroke-width="2"
let innerRect = CGRect(x: 6, y: 6, width: 116, height: 116)
let innerPath = CGPath(roundedRect: innerRect, cornerWidth: 22, cornerHeight: 22, transform: nil)
ctx.setFillColor(srgb(0x171a22))
ctx.addPath(innerPath)
ctx.fillPath()

ctx.setStrokeColor(srgb(0xf8fafc, alpha: 0.22))
ctx.setLineWidth(2)
ctx.addPath(innerPath)
ctx.strokePath()

// Prompt chevron: M36 46 L56 64 L36 82, stroke="#f8fafc" stroke-width="8" round cap/join
ctx.setStrokeColor(srgb(0xf8fafc))
ctx.setLineWidth(8)
ctx.setLineCap(.round)
ctx.setLineJoin(.round)
ctx.beginPath()
ctx.move(to: CGPoint(x: 36, y: 46))
ctx.addLine(to: CGPoint(x: 56, y: 64))
ctx.addLine(to: CGPoint(x: 36, y: 82))
ctx.strokePath()

// Underscore line: (66, 82) -> (92, 82), stroke="#f8fafc" stroke-width="8" round cap
ctx.beginPath()
ctx.move(to: CGPoint(x: 66, y: 82))
ctx.addLine(to: CGPoint(x: 92, y: 82))
ctx.strokePath()

// Status dot: cx="94" cy="36" r="7" fill="#f59e0b"
ctx.setFillColor(srgb(0xf59e0b))
ctx.fillEllipse(in: CGRect(x: 94 - 7, y: 36 - 7, width: 14, height: 14))

guard let image = ctx.makeImage() else {
    FileHandle.standardError.write(Data("Failed to create CGImage\n".utf8))
    exit(1)
}

let outputURL = URL(fileURLWithPath: outputPath)
let parentDir = outputURL.deletingLastPathComponent()
try FileManager.default.createDirectory(at: parentDir, withIntermediateDirectories: true)

guard let destination = CGImageDestinationCreateWithURL(
    outputURL as CFURL,
    "public.png" as CFString,
    1,
    nil
) else {
    FileHandle.standardError.write(Data("Failed to create PNG destination at \(outputPath)\n".utf8))
    exit(1)
}

CGImageDestinationAddImage(destination, image, nil)
guard CGImageDestinationFinalize(destination) else {
    FileHandle.standardError.write(Data("Failed to write PNG to \(outputPath)\n".utf8))
    exit(1)
}
