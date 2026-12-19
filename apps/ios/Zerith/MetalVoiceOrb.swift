import MetalKit
import simd
import SwiftUI

/// Orb volumétrico renderizado em Metal com shader MSL compilado em runtime
/// (zero dependências externas, inspirado em `Jazzik/AIOrb` / `krispuckett/murmur`).
/// Reage em 60–120 fps às 3 bandas de áudio (`bass`, `mid`, `treble`) e à fase atual.
struct MetalVoiceOrbView: UIViewRepresentable {
    let phase: VoicePhase
    let style: String
    let level: Double
    let bass: Double
    let mid: Double
    let treble: Double

    static var isSupported: Bool {
        MTLCreateSystemDefaultDevice() != nil
    }

    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    func makeUIView(context: Context) -> MTKView {
        let view = MTKView()
        view.isOpaque = false
        view.backgroundColor = .clear
        view.layer.isOpaque = false
        view.framebufferOnly = true
        view.colorPixelFormat = .bgra8Unorm
        view.clearColor = MTLClearColorMake(0, 0, 0, 0)
        view.preferredFramesPerSecond = 60
        view.enableSetNeedsDisplay = false
        view.isPaused = false
        if let device = MTLCreateSystemDefaultDevice() {
            view.device = device
            context.coordinator.configure(device: device, pixelFormat: view.colorPixelFormat)
        }
        view.delegate = context.coordinator
        context.coordinator.updateTargets(
            phase: phase,
            style: style,
            level: level,
            bass: bass,
            mid: mid,
            treble: treble
        )
        return view
    }

    func updateUIView(_ uiView: MTKView, context: Context) {
        context.coordinator.updateTargets(
            phase: phase,
            style: style,
            level: level,
            bass: bass,
            mid: mid,
            treble: treble
        )
    }

    final class Coordinator: NSObject, MTKViewDelegate {
        struct OrbUniforms {
            var time: Float
            var energy: Float
            var bass: Float
            var mid: Float
            var treble: Float
            var phaseIndex: Int32
            var styleIndex: Int32
            var pad: Int32
            var resolution: SIMD2<Float>
        }

        private var commandQueue: MTLCommandQueue?
        private var pipelineState: MTLRenderPipelineState?
        private let startDate = Date()

        private var targetEnergy: Float = 0
        private var targetBass: Float = 0
        private var targetMid: Float = 0
        private var targetTreble: Float = 0
        private var phaseIndex: Int32 = 0
        private var styleIndex: Int32 = 0

        private var smoothEnergy: Float = 0
        private var smoothBass: Float = 0
        private var smoothMid: Float = 0
        private var smoothTreble: Float = 0

        func configure(device: MTLDevice, pixelFormat: MTLPixelFormat) {
            self.commandQueue = device.makeCommandQueue()
            do {
                let library = try device.makeLibrary(source: MetalVoiceOrbView.shaderSource, options: nil)
                guard let vertexFn = library.makeFunction(name: "orb_vertex"),
                      let fragmentFn = library.makeFunction(name: "orb_fragment") else {
                    return
                }
                let descriptor = MTLRenderPipelineDescriptor()
                descriptor.vertexFunction = vertexFn
                descriptor.fragmentFunction = fragmentFn
                let attachment = descriptor.colorAttachments[0]
                attachment?.pixelFormat = pixelFormat
                attachment?.isBlendingEnabled = true
                attachment?.rgbBlendOperation = .add
                attachment?.alphaBlendOperation = .add
                attachment?.sourceRGBBlendFactor = .sourceAlpha
                attachment?.sourceAlphaBlendFactor = .one
                attachment?.destinationRGBBlendFactor = .oneMinusSourceAlpha
                attachment?.destinationAlphaBlendFactor = .oneMinusSourceAlpha
                self.pipelineState = try device.makeRenderPipelineState(descriptor: descriptor)
            } catch {
                self.pipelineState = nil
            }
        }

        func updateTargets(phase: VoicePhase, style: String, level: Double, bass: Double, mid: Double, treble: Double) {
            targetEnergy = Float(max(0, min(1, level)))
            targetBass = Float(max(0, min(1, bass)))
            targetMid = Float(max(0, min(1, mid)))
            targetTreble = Float(max(0, min(1, treble)))
            phaseIndex = Coordinator.mapPhase(phase)
            switch style {
            case "constellation": styleIndex = 1
            case "cubes": styleIndex = 2
            default: styleIndex = 0
            }
        }

        private static func mapPhase(_ phase: VoicePhase) -> Int32 {
            switch phase {
            case .idle: return 0
            case .listening: return 1
            case .thinking: return 2
            case .acting: return 3
            case .speaking: return 4
            case .approval: return 5
            case .error: return 6
            }
        }

        func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

        func draw(in view: MTKView) {
            guard let pipelineState = pipelineState,
                  let commandQueue = commandQueue,
                  let descriptor = view.currentRenderPassDescriptor,
                  let drawable = view.currentDrawable,
                  let commandBuffer = commandQueue.makeCommandBuffer(),
                  let encoder = commandBuffer.makeRenderCommandEncoder(descriptor: descriptor) else {
                return
            }

            // Envelope rápido no ataque (0.28) e suave na queda (0.10), inspirado no AIOrb.
            let eLerp: Float = targetEnergy > smoothEnergy ? 0.28 : 0.10
            let bLerp: Float = targetBass > smoothBass ? 0.28 : 0.10
            let mLerp: Float = targetMid > smoothMid ? 0.28 : 0.10
            let tLerp: Float = targetTreble > smoothTreble ? 0.28 : 0.10
            smoothEnergy += (targetEnergy - smoothEnergy) * eLerp
            smoothBass += (targetBass - smoothBass) * bLerp
            smoothMid += (targetMid - smoothMid) * mLerp
            smoothTreble += (targetTreble - smoothTreble) * tLerp

            let elapsed = Float(Date().timeIntervalSince(startDate))
            let size = view.drawableSize
            var uniforms = OrbUniforms(
                time: elapsed,
                energy: smoothEnergy,
                bass: smoothBass,
                mid: smoothMid,
                treble: smoothTreble,
                phaseIndex: phaseIndex,
                styleIndex: styleIndex,
                pad: 0,
                resolution: SIMD2<Float>(Float(max(1, size.width)), Float(max(1, size.height)))
            )

            encoder.setRenderPipelineState(pipelineState)
            encoder.setFragmentBytes(&uniforms, length: MemoryLayout<OrbUniforms>.stride, index: 0)
            encoder.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
            encoder.endEncoding()
            commandBuffer.present(drawable)
            commandBuffer.commit()
        }
    }

    // Shader MSL 100% autocontido (compilado em runtime no dispositivo).
    private static let shaderSource = """
    #include <metal_stdlib>
    using namespace metal;

    struct OrbUniforms {
        float time;
        float energy;
        float bass;
        float mid;
        float treble;
        int phaseIndex;
        int styleIndex;
        int pad;
        float2 resolution;
    };

    struct VertexOut {
        float4 position [[position]];
        float2 uv;
    };

    vertex VertexOut orb_vertex(uint vid [[vertex_id]]) {
        const float2 pos[4] = {
            float2(-1.0, -1.0),
            float2( 1.0, -1.0),
            float2(-1.0,  1.0),
            float2( 1.0,  1.0)
        };
        VertexOut out;
        out.position = float4(pos[vid], 0.0, 1.0);
        out.uv = pos[vid];
        return out;
    }

    static float hash21(float2 p) {
        p = fract(p * float2(123.34, 456.21));
        p += dot(p, p + 45.32);
        return fract(p.x * p.y);
    }

    static float noise2d(float2 p) {
        float2 i = floor(p);
        float2 f = fract(p);
        float2 u = f * f * (3.0 - 2.0 * f);
        float a = hash21(i);
        float b = hash21(i + float2(1.0, 0.0));
        float c = hash21(i + float2(0.0, 1.0));
        float d = hash21(i + float2(1.0, 1.0));
        return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
    }

    static float fbm(float2 p) {
        float value = 0.0;
        float amp = 0.5;
        float2 shift = float2(100.0, 100.0);
        float2x2 rot = float2x2(float2(0.8, 0.6), float2(-0.6, 0.8));
        for (int i = 0; i < 4; i++) {
            value += amp * noise2d(p);
            p = rot * p * 2.02 + shift;
            amp *= 0.5;
        }
        return value;
    }

    static void phase_palette(int phaseIndex, thread float3 &c1, thread float3 &c2, thread float3 &c3, thread float3 &core) {
        if (phaseIndex == 1) {
            // listening: ice-cyan / pearl
            c1 = float3(0.32, 0.86, 1.00);
            c2 = float3(0.72, 0.95, 1.00);
            c3 = float3(0.28, 0.54, 1.00);
            core = float3(0.05, 0.14, 0.24);
        } else if (phaseIndex == 2 || phaseIndex == 3) {
            // thinking / acting: indigo / violet liquid
            c1 = float3(0.54, 0.44, 1.00);
            c2 = float3(0.80, 0.42, 1.00);
            c3 = float3(0.26, 0.64, 1.00);
            core = float3(0.09, 0.07, 0.22);
        } else if (phaseIndex == 4) {
            // speaking: emerald-cyan
            c1 = float3(0.20, 0.94, 0.74);
            c2 = float3(0.34, 0.86, 1.00);
            c3 = float3(0.72, 1.00, 0.88);
            core = float3(0.04, 0.16, 0.17);
        } else if (phaseIndex == 5) {
            // approval: warm amber
            c1 = float3(1.00, 0.74, 0.28);
            c2 = float3(1.00, 0.52, 0.22);
            c3 = float3(1.00, 0.90, 0.60);
            core = float3(0.18, 0.10, 0.04);
        } else if (phaseIndex == 6) {
            // error: crimson
            c1 = float3(1.00, 0.34, 0.40);
            c2 = float3(0.96, 0.24, 0.50);
            c3 = float3(1.00, 0.64, 0.58);
            core = float3(0.18, 0.05, 0.07);
        } else {
            // idle: cool obsidian pearl
            c1 = float3(0.48, 0.78, 1.00);
            c2 = float3(0.62, 0.54, 0.98);
            c3 = float3(0.84, 0.92, 1.00);
            core = float3(0.06, 0.08, 0.14);
        }
    }

    fragment float4 orb_fragment(VertexOut in [[stage_in]], constant OrbUniforms &u [[buffer(0)]]) {
        float aspect = u.resolution.x / max(1.0, u.resolution.y);
        float2 p = float2(in.uv.x * aspect, in.uv.y);
        float dist = length(p);

        float3 c1, c2, c3, core;
        phase_palette(u.phaseIndex, c1, c2, c3, core);

        float speed = (u.phaseIndex == 3) ? 1.65 : ((u.phaseIndex == 1 || u.phaseIndex == 4) ? 1.20 : 0.65);
        float t = u.time * speed;

        // Deformação sutil orgânica guiada por graves + médios.
        float angle = atan2(p.y, p.x);
        float wobble = (0.012 + u.mid * 0.042) * sin(angle * 3.0 + t * 2.1)
                     + (0.008 + u.treble * 0.025) * cos(angle * 5.0 - t * 2.7);
        float radius = 0.64 + 0.018 * sin(t * 1.4) + u.bass * 0.095 + wobble;

        // Halo atmosférico externo.
        float halo = exp(-max(0.0, dist - radius * 0.75) * 4.2) * (0.28 + u.energy * 0.32);
        float3 haloColor = mix(c1, c2, 0.5 + 0.5 * sin(angle + t * 0.7)) * halo;

        // Máscara suave da esfera de vidro.
        float sphereMask = 1.0 - smoothstep(radius - 0.018, radius + 0.016, dist);
        if (sphereMask <= 0.001) {
            return float4(haloColor, clamp(halo * 0.85, 0.0, 1.0));
        }

        // Normal esférica 3D para Fresnel e reflexos.
        float2 sp = p / max(0.001, radius);
        float r2 = dot(sp, sp);
        float nz = sqrt(max(0.0, 1.0 - r2));
        float3 normal = normalize(float3(sp, nz));
        float fresnel = pow(1.0 - nz, 2.6);

        // Fluxo interno — 3 estilos inspirados no Jazzik/AIOrb (Fluid, Constellation, Kinetic Cubes).
        float3 bodyColor = core;
        if (u.styleIndex == 1) {
            // Constellation: constelação 3D com nós estelares e filamentos luminosos.
            float3 nodes[14];
            for (int i = 0; i < 14; i++) {
                float fi = float(i);
                float a = fi * 2.39996 + t * (0.28 + 0.04 * float(i % 3));
                float el = sin(fi * 1.17 + t * 0.42 + u.mid * 0.5) * 0.62;
                float rad = 0.34 + 0.38 * (0.5 + 0.5 * sin(fi * 0.91 - t * 0.33)) + u.bass * 0.10;
                float ca = cos(a);
                float sa = sin(a);
                float ce = cos(el);
                nodes[i] = float3(ca * ce * rad, sin(el) * rad, sa * ce * rad);
            }
            float3 bg = mix(float3(0.02, 0.03, 0.07), core * 0.95, 0.65);
            float3 stars = float3(0.0);
            for (int i = 0; i < 14; i++) {
                float depth = 0.55 + 0.45 * clamp(nodes[i].z * 0.9 + 0.5, 0.0, 1.0);
                float2 np = nodes[i].xy;
                float d = length(sp - np);
                float glow = exp(-d * (22.0 - u.treble * 6.0)) * depth;
                float dotCore = smoothstep(0.048, 0.012, d) * depth;
                float3 nc = mix(c1, c3, float(i % 3) * 0.45);
                stars += nc * glow * (0.65 + u.energy * 0.85) + float3(1.0) * dotCore * 0.85;
            }
            float3 links = float3(0.0);
            for (int i = 0; i < 14; i++) {
                for (int j = i + 1; j < 14; j++) {
                    float d3 = length(nodes[i] - nodes[j]);
                    if (d3 < 0.58) {
                        float2 a = nodes[i].xy;
                        float2 b = nodes[j].xy;
                        float2 ab = b - a;
                        float h = clamp(dot(sp - a, ab) / max(0.0001, dot(ab, ab)), 0.0, 1.0);
                        float lineDist = length(sp - (a + ab * h));
                        float alpha = (1.0 - d3 / 0.58) * exp(-lineDist * 65.0);
                        links += mix(c1, c2, h) * alpha * (0.28 + u.mid * 0.65);
                    }
                }
            }
            bodyColor = bg + links + stars;
        } else if (u.styleIndex == 2) {
            // Kinetic Cubes: cluster cristalino 3D giratório reativo às bandas.
            float3 ro = float3(0.0, 0.0, 2.35);
            float3 rd = normalize(float3(sp * 0.92, -1.55));
            float ry = t * 0.72 + u.mid * 0.45;
            float rx = t * 0.48 + u.bass * 0.35;
            float cy = cos(ry), sy = sin(ry);
            float cx = cos(rx), sx = sin(rx);
            float distRay = 0.0;
            bool hit = false;
            float3 hp = float3(0.0);
            for (int step = 0; step < 30; step++) {
                float3 q = ro + rd * distRay;
                // Rotação Y depois X.
                float3 r1 = float3(q.x * cy - q.z * sy, q.y, q.x * sy + q.z * cy);
                float3 r2 = float3(r1.x, r1.y * cx - r1.z * sx, r1.y * sx + r1.z * cx);
                float halfSize = 0.44 + u.bass * 0.14;
                float3 bd = abs(r2) - float3(halfSize);
                float cubeMain = length(max(bd, 0.0)) + min(max(bd.x, max(bd.y, bd.z)), 0.0) - 0.06;
                // Cubo interno contra-rotativo.
                float3 r3 = float3(r2.x * cy + r2.z * sy, r2.y, -r2.x * sy + r2.z * cy);
                float3 bd2 = abs(r3) - float3(0.24 + u.treble * 0.10);
                float cubeInner = length(max(bd2, 0.0)) + min(max(bd2.x, max(bd2.y, bd2.z)), 0.0) - 0.03;
                float sdf = min(cubeMain, cubeInner);
                if (sdf < 0.008) {
                    hit = true;
                    hp = r2;
                    break;
                }
                distRay += sdf * 0.85;
                if (distRay > 4.5) break;
            }
            float3 bg = mix(float3(0.02, 0.03, 0.06), core, 0.55);
            if (hit) {
                float3 face = abs(hp);
                float edge = max(face.x, max(face.y, face.z));
                float wire = smoothstep(0.30, 0.44, min(face.x + face.y, min(face.y + face.z, face.x + face.z)) * 0.62);
                float shade = clamp(0.4 + 0.6 * (hp.y + 0.5), 0.15, 1.0);
                float3 cubeCol = mix(core * 1.4, c1, shade) + c2 * wire * (0.55 + u.treble * 0.9);
                cubeCol += c3 * smoothstep(0.36, 0.48, edge) * (0.35 + u.energy * 0.6);
                bodyColor = cubeCol;
            } else {
                float aura = exp(-length(sp) * 2.2) * (0.32 + u.energy * 0.35);
                bodyColor = bg + mix(c1, c2, 0.5 + 0.5 * sin(t)) * aura;
            }
        } else {
            // Fluid: fluxo líquido interno em duas camadas de FBM.
            float2 flowUv = sp * 1.55;
            float2 q = float2(
                fbm(flowUv + float2(t * 0.32, -t * 0.24)),
                fbm(flowUv + float2(-t * 0.28, t * 0.36) + float2(3.1, 1.7))
            );
            float n = fbm(flowUv + (1.4 + u.mid * 0.85) * q + float2(t * 0.14, -t * 0.18));
            float n2 = fbm(flowUv * 1.35 - q * 1.2 + float2(-t * 0.22, t * 0.16));

            float3 aurora = mix(core, c1, smoothstep(0.22, 0.72, n));
            aurora = mix(aurora, c2, smoothstep(0.38, 0.85, n2) * (0.68 + u.energy * 0.32));
            aurora += c3 * pow(max(0.0, n * n2), 2.1) * (0.55 + u.treble * 0.85);
            bodyColor = aurora;
        }

        // Luz especular vítrea no topo-esquerdo.
        float3 lightDir = normalize(float3(-0.48, 0.62, 0.62));
        float spec = pow(max(0.0, dot(normal, lightDir)), 14.0);
        float broadSpec = pow(max(0.0, dot(normal, lightDir)), 3.2) * 0.22;

        // Borda interna luminosa (rim light).
        float3 rimColor = mix(c1, float3(1.0), 0.45);
        float3 finalRgb = bodyColor
            + rimColor * fresnel * (0.72 + u.treble * 0.45)
            + float3(1.0) * (spec * 0.55 + broadSpec);

        // Mistura halo externo suave com o corpo da esfera.
        float3 outRgb = mix(haloColor, finalRgb, sphereMask);
        float outAlpha = clamp(max(sphereMask, halo * 0.85), 0.0, 1.0);
        return float4(outRgb, outAlpha);
    }
    """
}
