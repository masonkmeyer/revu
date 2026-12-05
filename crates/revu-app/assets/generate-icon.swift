// Run from the repository root: swift crates/revu-app/assets/generate-icon.swift
import AppKit

let size = 1024
let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: size, pixelsHigh: size,
    bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
    colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
NSGraphicsContext.saveGraphicsState()
NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
func color(_ r: CGFloat, _ g: CGFloat, _ b: CGFloat) -> NSColor {
    NSColor(srgbRed: r / 255, green: g / 255, blue: b / 255, alpha: 1)
}
func rounded(_ x: CGFloat, _ y: CGFloat, _ w: CGFloat, _ h: CGFloat, _ radius: CGFloat, _ fill: NSColor) {
    fill.setFill()
    NSBezierPath(roundedRect: NSRect(x: x, y: y, width: w, height: h), xRadius: radius, yRadius: radius).fill()
}
let background = NSBezierPath(roundedRect: NSRect(x: 64, y: 64, width: 896, height: 896), xRadius: 200, yRadius: 200)
NSGradient(starting: color(48, 54, 77), ending: color(24, 28, 43))!.draw(in: background, angle: -90)
let red = color(255, 132, 150)
let green = color(109, 235, 181)
rounded(200, 256, 252, 512, 44, color(65, 47, 65))
rounded(572, 256, 252, 512, 44, color(37, 67, 66))
let ribbon = NSBezierPath()
ribbon.move(to: NSPoint(x: 408, y: 608))
ribbon.curve(to: NSPoint(x: 616, y: 512), controlPoint1: NSPoint(x: 512, y: 608), controlPoint2: NSPoint(x: 512, y: 512))
ribbon.line(to: NSPoint(x: 616, y: 416))
ribbon.curve(to: NSPoint(x: 408, y: 512), controlPoint1: NSPoint(x: 512, y: 416), controlPoint2: NSPoint(x: 512, y: 512))
ribbon.close()
NSGradient(starting: red, ending: green)!.draw(in: ribbon, angle: 0)
for y: CGFloat in [656, 552, 448] {
    rounded(248, y, y == 552 ? 160 : 112, 32, 16, red)
}
for y: CGFloat in [656, 552, 448, 344] {
    rounded(616, y, y == 448 ? 160 : 112, 32, 16, green)
}
NSGraphicsContext.restoreGraphicsState()
let output = URL(fileURLWithPath: "crates/revu-app/assets/revu.png")
try bitmap.representation(using: .png, properties: [:])!.write(to: output)
