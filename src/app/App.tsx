import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { ChevronDown, GripVertical, X, RefreshCw, LoaderCircle, Play, Square } from "lucide-react";
import { ScopeTrack, COLORS, limitTime, timeLabel, type TimeView, type VoltageView } from "./ScopeTrack";
export type Envelope = { start_s: number; step_s: number; min: number[]; max: number[]; time_s?: number[]; valid?: boolean[] };
type StreamView = { running: boolean; digital: boolean; directory: string; sample_rate_hz: number; adc_bits: number; total_samples: number; samples_lost: number; samples_corrupt: number; sample_count: number; origin_s: number; duration_s: number; sequence: number; error: string | null; envelopes: Envelope[]; digital_bits: number; digital_envelopes: Envelope[]; stats: { min_v: number; max_v: number; mean_v: number }[] };
function fitStats(stats?: { min_v: number; max_v: number }): VoltageView { return stats ? { center: (stats.min_v + stats.max_v) / 2, division: Math.max(0.001, (stats.max_v - stats.min_v) / 6) } : { center: 0, division: 1 }; }
function hasRenderableEnvelope(envelope: Envelope) {
  const count = Math.min(envelope.min.length, envelope.max.length);
  if (!count) return false;
  return envelope.valid?.length === count ? envelope.valid.some(Boolean) : true;
}
function hasRenderableData(view: StreamView) {
  const envelopes = view.digital ? view.digital_envelopes : view.envelopes;
  return view.sample_count > 0 && envelopes.some(hasRenderableEnvelope);
}
function retainDisplayedData(view: StreamView, retained: StreamView): StreamView {
  return { ...view, sample_count: retained.sample_count, origin_s: retained.origin_s, duration_s: retained.duration_s, envelopes: retained.envelopes, digital_bits: retained.digital_bits, digital_envelopes: retained.digital_envelopes, stats: retained.stats };
}
const EMPTY_ENVELOPE: Envelope = { start_s: 0, step_s: 0, min: [], max: [] };
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription, DialogFooter } from "@/components/ui/dialog";
import { DropdownMenu, DropdownMenuTrigger, DropdownMenuContent, DropdownMenuItem, DropdownMenuLabel, DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuSeparator, DropdownMenuSub, DropdownMenuSubTrigger, DropdownMenuSubContent } from "@/components/ui/dropdown-menu";
import { PresetMenu, BIT_RATES, THRESHOLDS, VOLTAGE_SCALES, SAMPLE_RATES, WINDOW_LENGTHS, windowLabel } from "./PresetMenu";
import { Accordion, AccordionItem, AccordionTrigger, AccordionContent } from "@/components/ui/accordion";
import { Switch } from "@/components/ui/switch";
import { Badge } from "@/components/ui/badge";
import { Separator } from "@/components/ui/separator";
import { TooltipProvider } from "@/components/ui/tooltip";

const LIVE_FRAME_MS = 1000 / 60;
import { Sidebar, SidebarContent, SidebarFooter, SidebarGroup, SidebarGroupContent, SidebarGroupLabel, SidebarHeader, SidebarInset, SidebarProvider, SidebarTrigger } from "@/components/ui/sidebar";
import "../App.css";

export type Annotation = { start_s: number; end_s: number; row: string; text: string; value: number | null };
export type DisplayFormat = "hex" | "ascii" | "decimal" | "binary";
export type CaptureMode = "analog" | "digital";
type DecoderConfig = { protocol: string; bitrate: string; threshold: string; expression: string };
type DecodeResult = { annotations: Annotation[]; transitions: number[]; directory: string; origin_s: number };
type Device = { index: number; name: string; serial: string; in_use: boolean };
const IMU_FIRMWARE_PROTOCOL = "imu_firmware";
const IMU_CAN_BITRATE = "1000000";
const DEFAULT_DECODER: DecoderConfig = { protocol: "uart", bitrate: "115200", threshold: "1.65", expression: "" };
function decoderExpression(config: DecoderConfig, channel: number) {
  if (config.expression.trim()) return config.expression.trim();
  const rate = config.bitrate;
  const expressions: Record<string, string> = {
    uart: `uart:rx=${channel}:baudrate=${rate}:format=hex`,
    can: `can:can_rx=${channel}:nominal_bitrate=${rate}`,
    [IMU_FIRMWARE_PROTOCOL]: `${IMU_FIRMWARE_PROTOCOL}:can_rx=${channel}:nominal_bitrate=${rate}`,
    i2c: "i2c:scl=0:sda=1", spi: "spi:clk=0:mosi=1",
    guess_bitrate: `guess_bitrate:data=${channel}`,
    usb_signalling: "usb_signalling:dp=0:dm=1,usb_packet,usb_request",
    midi: `uart:rx=${channel}:baudrate=31250,midi`,
    modbus: `uart:rx=${channel}:baudrate=${rate},modbus`,
    lin: `uart:rx=${channel}:baudrate=${rate},lin`,
    dmx512: `uart:rx=${channel}:baudrate=250000:stop_bits=2,dmx512`,
    ps2: "ps2:clk=0:data=1", swd: "swd:swclk=0:swdio=1", mdio: "mdio:mdc=0:mdio=1",
    onewire_link: `onewire_link:owr=${channel}`, rgb_led_ws281x: `rgb_led_ws281x:din=${channel}`,
  };
  return expressions[config.protocol] ?? config.protocol;
}
const names: Record<string, string> = { uart: "UART / Serial", can: "CAN / CAN FD", [IMU_FIRMWARE_PROTOCOL]: "IMU firmware", i2c: "I²C", spi: "SPI", guess_bitrate: "Estimate bit rate", usb_signalling: "USB" };
const CORE_PROTOCOLS = ["uart", "can", "i2c", "spi"].map(id => ({ id, name: names[id] }));

function ScopeSelect({ id, label, value, onValueChange, options, className = "" }: {
  id?: string; label: string; value: string; onValueChange: (value: string) => void;
  options: { value: string; label: string }[]; className?: string;
}) {
  return <Select value={value} onValueChange={onValueChange}>
    <SelectTrigger id={id} aria-label={label} className={`h-8 w-full text-xs ${className}`}><SelectValue placeholder={label} /></SelectTrigger>
    <SelectContent position="popper" className="max-h-80">{options.map(option => <SelectItem key={option.value} value={option.value} className="text-xs">{option.label}</SelectItem>)}</SelectContent>
  </Select>;
}

export default function App() {
  const [devices, setDevices] = useState<Device[]>([]);
  const [device, setDevice] = useState(0);
  const [capture, setCapture] = useState<StreamView | null>(null);
  const [captureMode, setCaptureMode] = useState<CaptureMode>("analog");
  const [digitalVisible, setDigitalVisible] = useState<boolean[]>(() => Array(16).fill(true));
  const [pending, setPending] = useState<"start" | "stop" | null>(null);
  const busy = pending !== null;
  const [running, setRunning] = useState(false);
  const operation = useRef(false);
  const runningRef = useRef(false);
  const firstFrame = useRef(false);
  const justStopped = useRef(false);
  const lastDisplay = useRef<StreamView | null>(null);
  const lastSequence = useRef<number | null>(null);
  const lastViewport = useRef("");
  const viewRef = useRef<TimeView>({ start: 0, span: 0.1 });
  const [message, setMessage] = useState("");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [sampleRate, setSampleRate] = useState("1");
  const [durationMs, setDurationMs] = useState("100");
  const [mode, setMode] = useState<"pan" | "window">("window");
  const [format, setFormat] = useState<DisplayFormat>("hex");
  const [time, setTime] = useState<TimeView>({ start: 0, span: 0.1 });
  const [voltage, setVoltage] = useState<VoltageView[]>([{ center: 0, division: 1 }, { center: 0, division: 1 }]);
  const [autoYAxis, setAutoYAxis] = useState([false, false]);
  const [order, setOrder] = useState([0, 1]);
  const [configs, setConfigs] = useState<DecoderConfig[]>([{ ...DEFAULT_DECODER }, { ...DEFAULT_DECODER }]);
  const [decoders, setDecoders] = useState<{ id: string; name: string }[]>([]);
  const [results, setResults] = useState<(DecodeResult | null)[]>([null, null]);
  const [errors, setErrors] = useState(["", ""]);
  const [decoding, setDecoding] = useState(false);
  const [advanced, setAdvanced] = useState<number | null>(null);
  const [details, setDetails] = useState("");
  const [hysteresis, setHysteresis] = useState("0.1");
  const [differential, setDifferential] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const dragChannel = useRef<number | null>(null);
  const previewSequence = useRef(0);
  const browserPreview = typeof window !== "undefined" && (new URLSearchParams(window.location.search).get("simulation") === "1" || window.location.hash === "#simulation" || typeof (window as unknown as { __TAURI_INTERNALS__?: { invoke?: unknown } }).__TAURI_INTERNALS__?.invoke !== "function");
  const rate = capture?.sample_rate_hz ?? 1e6;
  viewRef.current = time;
  const duration = capture?.duration_s || Number(durationMs) / 1000;
  const isDigital = capture?.digital ?? captureMode === "digital";
  const digitalBits = capture?.digital_bits || 16;
  const digitalChannels = Array.from({ length: digitalBits }, (_, index) => index).filter(index => digitalVisible[index] ?? true);
  const digitalColors = ["#171717", "#404040", "#737373", "#a3a3a3"];
  const numericSampleRate = Number(sampleRate);
  const validWindowLengths = Number.isFinite(numericSampleRate) && numericSampleRate > 0
    ? WINDOW_LENGTHS.filter(option => Number(option.value) * numericSampleRate * 1000 >= 8)
    : WINDOW_LENGTHS;
  useEffect(() => {
    const rateMs = Number(sampleRate), currentMs = Number(durationMs);
    const minimumMs = 8 / (rateMs * 1000);
    if (!Number.isFinite(rateMs) || rateMs <= 0 || !Number.isFinite(currentMs) || currentMs >= minimumMs) return;
    const preset = WINDOW_LENGTHS.find(option => Number(option.value) >= minimumMs);
    setDurationMs(preset?.value ?? String(minimumMs));
  }, [sampleRate, durationMs]);
  function setAutoScale(channel: number, enabled: boolean) {
    setAutoYAxis(current => current.map((value, index) => index === channel ? enabled : value));
    if (!enabled) setVoltage(current => current.map((value, index) => index === channel ? fitStats(capture?.stats[channel]) : value));
  }
  function previewSnapshot(startS: number | null, spanS: number | null, pixels: number): StreamView {
    const sampleRateHz = Math.max(1, Number(sampleRate) * 1e6);
    const durationS = Math.max(8 / sampleRateHz, Number(durationMs) / 1000);
    const requestedSpan = Math.max(8 / sampleRateHz, spanS ?? durationS);
    const sampleSpan = Math.max(8, Math.ceil(requestedSpan * sampleRateHz));
    const count = Math.min(2048, Math.max(8, Math.min(pixels, sampleSpan)));
    const step = Math.max(1, Math.ceil(sampleSpan / count));
    const first = Math.max(0, Math.floor((startS ?? 0) * sampleRateHz));
    const sequence = ++previewSequence.current;
    const envelopes = [0, 1].map(channel => {
      const min: number[] = [], max: number[] = [];
      for (let bucket = 0; bucket < count; bucket++) {
        let lo = Infinity, hi = -Infinity;
        const probes = Math.min(step, 32);
        for (let probe = 0; probe < probes; probe++) {
          const sample = first + bucket * step + Math.floor(probe * step / probes);
          const bit = Math.floor(sample / Math.max(2, Math.round(sampleRateHz / 500000))) % 2;
          const ripple = Math.sin((sample + sequence * 3) * 0.03) * 0.01;
          const value = channel === 0 ? (bit ? 3.3 : 0.1) + ripple : (bit ? 2.5 : 1.2) - ripple;
          lo = Math.min(lo, value); hi = Math.max(hi, value);
        }
        min.push(lo); max.push(hi);
      }
      return { start_s: first / sampleRateHz, step_s: step / sampleRateHz, min, max, time_s: [], valid: [] };
    });
    return { running: true, digital: false, directory: "browser simulation", sample_rate_hz: sampleRateHz, adc_bits: 14,
      total_samples: sequence * sampleSpan, samples_lost: 0, samples_corrupt: 0, sample_count: sampleSpan,
      origin_s: 0, duration_s: durationS, sequence, error: null, envelopes,
      digital_bits: 0, digital_envelopes: [],
      stats: [{ min_v: 0.09, max_v: 3.31, mean_v: 1.7 }, { min_v: 1.19, max_v: 2.51, mean_v: 1.85 }] };
  }
  async function discover() {
    if (browserPreview) {
      setDevices([{ index: 0, name: "Browser simulation", serial: "PREVIEW", in_use: false }]);
      setDecoders(CORE_PROTOCOLS);
      return;
    }
    try {
      const found = await invoke<Device[]>("discover_ad3"); setDevices(found);
      if (found.length) setDevice(found[0].index); else setMessage("Connect an Analog Discovery 3, then refresh devices.");
    } catch (e) { setMessage(String(e)); }
  }
  useEffect(() => { void discover(); if (!browserPreview) invoke<{ id: string; name: string }[]>("available_decoders").then(setDecoders).catch(e => setMessage(String(e))); }, [browserPreview]);
  useEffect(() => {
    if (browserPreview || advanced === null || configs[advanced].protocol === "off") return;
    let active = true; setDetails("");
    invoke<string>("decoder_details", { id: configs[advanced].protocol }).then(value => { if (active) setDetails(value); }).catch(e => { if (active) setDetails(String(e)); });
    return () => { active = false; };
  }, [advanced, configs]);
  function updateConfig(channel: number, change: Partial<DecoderConfig>) { setConfigs(current => current.map((config, index) => index === channel ? { ...config, ...change } : config)); }
  function fit() { setTime({ start: 0, span: duration }); setAutoYAxis([false, false]); if (capture) setVoltage(capture.stats.map(fitStats)); }
  function selectCaptureMode(value: string) {
    if (value !== "analog" && value !== "digital") return;
    setCaptureMode(value);
    setCapture(null);
    setResults([null, null]);
    setErrors(["", ""]);
  }
  function setDigitalChannelVisible(channel: number, visible: boolean) {
    setDigitalVisible(current => current.map((value, index) => index === channel ? visible : value));
  }
  async function toggleStream() {
    if (operation.current) return;
    const action = running ? "stop" : "start";
    operation.current = true; setPending(action); setMessage("");
    try {
      if (action === "stop") {
        // Reflect the click immediately and keep the last good frame visible
        // while the worker flushes the capture and releases the device.
        justStopped.current = true; runningRef.current = false; setRunning(false);
        if (!browserPreview) await invoke("stop_stream");
        setRefresh(r => r + 1);
      } else {
        const hz = Number(sampleRate) * 1e6, windowMs = Number(durationMs);
        if (!Number.isFinite(hz) || hz <= 0 || !Number.isFinite(windowMs) || windowMs <= 0) throw new Error("Enter a positive sample rate and display window.");
        firstFrame.current = true; justStopped.current = false; lastDisplay.current = null; lastSequence.current = null; lastViewport.current = ""; setCapture(null); setResults([null, null]);
        if (!browserPreview) await invoke("start_stream", { index: device, sampleRateHz: hz, windowMs, digital: captureMode === "digital" });
        // The backend returns once its shared state is available; hardware
        // setup continues in the worker and is reported through snapshots.
        runningRef.current = true; setRunning(true);
      }
    } catch (e) {
      setMessage(String(e));
      if (action === "start") { runningRef.current = false; setRunning(false); setCapture(null); }
      else { justStopped.current = false; runningRef.current = true; setRunning(true); }
    } finally { operation.current = false; setPending(null); }
  }
  useEffect(() => {
    if (!running && !capture) return;
    let active = true; let timer = 0;
    const poll = async () => {
      const requestedAt = performance.now();
      try {
        const startS = firstFrame.current ? null : viewRef.current.start;
        const spanS = firstFrame.current ? null : viewRef.current.span;
        const pixels = Math.min(2048, Math.ceil(window.innerWidth));
        const viewport = `${startS ?? "all"}:${spanS ?? "all"}:${pixels}`;
        const view = browserPreview
          ? previewSnapshot(startS, spanS, pixels)
          : await invoke<StreamView>("stream_snapshot", { startS, spanS, pixels });
        if (!active) return;
        const firstData = firstFrame.current && view.sample_count > 0;
        const changed = lastSequence.current !== view.sequence || lastViewport.current !== viewport || firstData || !view.running || justStopped.current;
        lastSequence.current = view.sequence;
        lastViewport.current = viewport;
        if (!changed) {
          if (active && runningRef.current) timer = window.setTimeout(poll, Math.max(0, LIVE_FRAME_MS - (performance.now() - requestedAt)));
          return;
        }
        // A gap or a final snapshot can still report retained samples while
        // returning no buckets for the requested viewport. Never replace a
        // valid trace with that transient empty frame.
        const retained = !hasRenderableData(view) ? lastDisplay.current : null;
        const displayView = retained ? retainDisplayedData(view, retained) : view;
        if (hasRenderableData(view)) lastDisplay.current = view;
        setCapture(displayView);
        if (displayView.error) setMessage(displayView.error);
        if (firstFrame.current && displayView.sample_count > 0) {
          setTime({ start: 0, span: Number(durationMs) / 1000 });
          if (!displayView.digital) setVoltage(displayView.stats.map(fitStats));
          firstFrame.current = false;
        }
        if (!view.running && (running || justStopped.current)) {
          justStopped.current = false; runningRef.current = false;
          setRunning(false);
          const requestedSpan = Number(durationMs) / 1000;
          const finalSpan = displayView.duration_s > 0 ? Math.min(requestedSpan, displayView.duration_s) : requestedSpan;
          const minimumSpan = 1 / view.sample_rate_hz;
          setTime(current => current.start >= 0 && current.start + current.span <= finalSpan + minimumSpan
            ? current
            : { start: 0, span: Math.max(minimumSpan, finalSpan) });
          if (!view.digital) setVoltage(view.stats.map(fitStats));
        }
      } catch (e) {
        if (active && !operation.current) { setMessage(String(e)); runningRef.current = false; setRunning(false); }
      }
      if (active && runningRef.current) timer = window.setTimeout(poll, Math.max(0, LIVE_FRAME_MS - (performance.now() - requestedAt)));
    };
    // Requests stay serialized, so slower snapshots reduce the effective frame
    // rate instead of accumulating concurrent IPC work.
    timer = window.setTimeout(poll, LIVE_FRAME_MS);
    return () => { active = false; window.clearTimeout(timer); };
  }, [running, time, refresh, durationMs, browserPreview]);
  useEffect(() => () => { if (!browserPreview) void invoke("stop_stream").catch(() => {}); }, [browserPreview]);
  useEffect(() => {
    setResults([null, null]); setErrors(["", ""]); setDecoding(false);
    if (!capture && !running) return;
    if (browserPreview || isDigital) return;
    let active = true; let timer = 0;
    const decode = async () => {
      setDecoding(true);
      try {
        const parameters = configs.map(config => {
          if (config.protocol === "off") return null;
          if (!config.bitrate.trim() || !Number.isFinite(Number(config.bitrate)) || Number(config.bitrate) <= 0) throw new Error("Enter a positive bit rate.");
          if (configs.some(c => !c.threshold.trim() || !Number.isFinite(Number(c.threshold))) || !hysteresis.trim() || !Number.isFinite(Number(hysteresis))) throw new Error("Enter numeric thresholds.");
          return { expression: decoderExpression(config, configs.indexOf(config)), thresholds: configs.map(c => Number(c.threshold)), hysteresis_v: Number(hysteresis), differential };
        });
        const decoded = await invoke<{ origin_s: number; results: ({ Ok: DecodeResult } | { Err: string })[] }>("decode_stream", { configs: parameters });
        if (active) {
          setResults(decoded.results.map(result => "Ok" in result ? { ...result.Ok, origin_s: decoded.origin_s } : null));
          setErrors(decoded.results.map(result => "Err" in result && result.Err !== "Decoder off" ? result.Err : ""));
        }
      } catch (e) { if (active && !String(e).includes("Waiting for clean")) setErrors([String(e), String(e)]); }
      if (active) { setDecoding(false); if (running) timer = window.setTimeout(decode, 500); }
    };
    timer = window.setTimeout(decode, running ? 800 : 200);
    return () => { active = false; window.clearTimeout(timer); };
  }, [running, configs, hysteresis, differential, refresh, browserPreview, isDigital]);
  const protocolList = [{ id: IMU_FIRMWARE_PROTOCOL, name: "IMU firmware" }, ...(decoders.length ? decoders : CORE_PROTOCOLS)].sort((a, b) => {
    const common = [IMU_FIRMWARE_PROTOCOL, "uart", "can", "i2c", "spi", "guess_bitrate", "usb_signalling"];
    const ai = common.indexOf(a.id), bi = common.indexOf(b.id);
    return (ai < 0 ? 100 : ai) - (bi < 0 ? 100 : bi) || a.name.localeCompare(b.name);
  });
  const protocolOptions = protocolList.map(d => ({ value: d.id, label: names[d.id] ?? d.name }));
  return <TooltipProvider delayDuration={300}>
    {/* Layout adapted from the official shadcn/ui dashboard-01 block. */}
    <SidebarProvider className="h-svh min-h-0" style={{ "--sidebar-width": "17rem", "--header-height": "3.5rem" } as React.CSSProperties}>
      <Sidebar variant="inset" collapsible="offcanvas">
        <SidebarHeader className="h-14 flex-row items-center gap-3 px-4">
          <div><h1 className="text-sm font-semibold tracking-tight">Analog Logic</h1><p className="text-[10px] text-muted-foreground">Voltage · time · decode</p></div>
        </SidebarHeader>
        <SidebarContent className="gap-0">
          {!isDigital && order.map(channel => <SidebarGroup key={channel} className="px-4 pb-4" onDragOver={e => { if (dragChannel.current !== null) e.preventDefault(); }} onDrop={e => { e.preventDefault(); if (dragChannel.current !== null && dragChannel.current !== channel) setOrder(current => [...current].reverse()); dragChannel.current = null; }}>
            <SidebarGroupLabel className="mb-2 h-8 cursor-grab gap-2 px-0" draggable onDragStart={e => { dragChannel.current = channel; e.dataTransfer.setData("text/plain", `A${channel + 1}`); }} onDragEnd={() => { dragChannel.current = null; }} title="Drag to reorder channels">
              <GripVertical className="size-3.5" /><span className="size-2 rounded-sm" style={{ background: COLORS[channel] }} /><span className="text-sm font-semibold" style={{ color: COLORS[channel] }}>A{channel + 1}</span><span className="ml-auto text-[10px] font-normal">Analog input</span>
            </SidebarGroupLabel>
            <SidebarGroupContent className="space-y-3">
              <div className="space-y-1.5"><Label htmlFor={`protocol-${channel}`} className="text-xs text-muted-foreground">Protocol</Label>
                <ScopeSelect id={`protocol-${channel}`} label={`A${channel + 1} protocol`} value={configs[channel].protocol} onValueChange={value => updateConfig(channel, { protocol: value, expression: "", ...(value === "can" || value === IMU_FIRMWARE_PROTOCOL ? { bitrate: IMU_CAN_BITRATE } : {}) })} options={[{ value: "off", label: "Off" }, ...protocolOptions]} />
              </div>
              {configs[channel].protocol !== "off" && <div className="grid grid-cols-2 gap-2">
                <div className="space-y-1.5"><Label htmlFor={`bitrate-${channel}`} className="text-[11px] text-muted-foreground">Bit rate · bit/s</Label><PresetMenu id={`bitrate-${channel}`} label={`A${channel + 1} bit rate`} value={configs[channel].bitrate} options={BIT_RATES} min={1} unit="bit/s" onChange={value => updateConfig(channel, { bitrate: value })} /></div>
                <div className="space-y-1.5"><Label htmlFor={`threshold-${channel}`} className="text-[11px] text-muted-foreground">Threshold · V</Label><PresetMenu id={`threshold-${channel}`} label={`A${channel + 1} logic threshold`} value={configs[channel].threshold} options={THRESHOLDS} unit="V" onChange={value => updateConfig(channel, { threshold: value })} /></div>
              </div>}
              <div className="space-y-1.5"><Label htmlFor={`voltage-${channel}`} className="text-[11px] text-muted-foreground">Voltage scale</Label>
                <PresetMenu id={`voltage-${channel}`} label={`A${channel + 1} voltage scale`} value={String(voltage[channel].division)} options={VOLTAGE_SCALES} unit="V/div" min={0.00001} disabled={autoYAxis[channel]} onChange={value => { setAutoScale(channel, false); setVoltage(v => v.map((old, i) => i === channel ? { ...old, division: Number(value) } : old)); }} action={{ label: "Fit voltage to signal", run: () => { setAutoScale(channel, false); setVoltage(v => v.map((old, i) => i === channel ? fitStats(capture?.stats[channel]) : old)); } }} />
                <div className="mt-2 flex items-center justify-between gap-2"><Label htmlFor={`auto-y-${channel}`} className="text-[11px] text-muted-foreground">Automatic Y scale</Label><Switch id={`auto-y-${channel}`} aria-label={`A${channel + 1} automatic Y scale`} checked={autoYAxis[channel]} onCheckedChange={checked => setAutoScale(channel, checked)} /></div>
              </div>
              <div className="flex items-center justify-between gap-2"><span className="text-[10px] text-muted-foreground">{decoding ? "Decoding…" : results[channel] ? `${results[channel]!.annotations.filter(a => a.value !== null).length} values · ${results[channel]!.transitions[channel]} edges` : capture ? "No decode" : "No data"}</span>
                <DropdownMenu><DropdownMenuTrigger asChild><Button variant="ghost" size="sm" className="h-6 px-1 text-[10px]" aria-label={`A${channel + 1} options`}>Options<ChevronDown className="size-3" /></Button></DropdownMenuTrigger><DropdownMenuContent align="end"><DropdownMenuLabel>A{channel + 1}</DropdownMenuLabel><DropdownMenuItem onSelect={() => { setAutoScale(channel, false); setVoltage(v => v.map((old, i) => i === channel ? fitStats(capture?.stats[channel]) : old)); }}>Fit voltage</DropdownMenuItem><DropdownMenuItem disabled={configs[channel].protocol === "off"} onSelect={() => setAdvanced(channel)}>Decoder options…</DropdownMenuItem></DropdownMenuContent></DropdownMenu>
              </div>
              {errors[channel] && <p className="max-h-20 overflow-auto break-words text-[11px] text-destructive" role="alert">{errors[channel]}</p>}
            </SidebarGroupContent>
            {channel === order[0] && <Separator className="mt-5" />}
          </SidebarGroup>)}
          {isDigital && <SidebarGroup className="px-4 pb-4"><SidebarGroupLabel className="mb-2 h-8 px-0"><span className="size-2 rounded-sm bg-primary" /><span className="text-sm font-semibold">Digital inputs</span><span className="ml-auto text-[10px] font-normal">{digitalChannels.length}/{digitalBits} visible</span></SidebarGroupLabel><SidebarGroupContent className="space-y-3"><p className="text-xs leading-relaxed text-muted-foreground">The AD3 captures all {digitalBits} inputs. Select the channels to show in the workspace.</p><div className="grid grid-cols-2 gap-x-3 gap-y-1">{Array.from({ length: digitalBits }, (_, channel) => <div key={channel} className="flex items-center justify-between gap-2"><Label htmlFor={`digital-${channel}`} className="text-xs font-mono">D{channel}</Label><Switch id={`digital-${channel}`} size="sm" aria-label={`Show D${channel}`} checked={digitalVisible[channel] ?? true} onCheckedChange={checked => setDigitalChannelVisible(channel, checked)} /></div>)}</div><div className="flex gap-2"><Button variant="outline" size="sm" className="h-7 flex-1 text-[10px]" onClick={() => setDigitalVisible(current => current.map(() => true))}>Show all</Button><Button variant="outline" size="sm" className="h-7 flex-1 text-[10px]" onClick={() => setDigitalVisible(current => current.map(() => false))}>Hide all</Button></div><p className="text-[10px] leading-relaxed text-muted-foreground">Selected traces are display-only; the packed <code>digital.u16le</code> log always contains every captured input.</p></SidebarGroupContent></SidebarGroup>}
        </SidebarContent>
        <SidebarFooter className="gap-3 p-4">
          <Separator /><div className="flex items-center gap-2"><span className={`size-1.5 rounded-full ${devices.length ? "bg-primary" : "bg-muted-foreground"}`} /><span className="text-xs text-muted-foreground">{browserPreview ? "Simulation preview" : devices.length ? "AD3 connected" : "No device"}</span><Button variant="ghost" size="icon-xs" className="ml-auto" aria-label="Refresh devices" disabled={running || busy} onClick={discover}><RefreshCw /></Button></div>
          {devices.length > 1 && <ScopeSelect label="AD3 device" value={String(device)} onValueChange={value => setDevice(Number(value))} options={devices.map(d => ({ value: String(d.index), label: `${d.name} · ${d.serial}` }))} />}
        </SidebarFooter>
      </Sidebar>
      <SidebarInset className="min-w-0 overflow-hidden border md:my-2 md:mr-2">
        <header className="flex h-14 shrink-0 items-center gap-3 border-b px-4">
          <SidebarTrigger aria-label="Toggle channel sidebar" /><Separator orientation="vertical" className="h-4!" /><h2 className="text-sm font-medium">Scope</h2>
          <Badge variant="outline" className="hidden text-[10px] lg:inline-flex">{isDigital ? `${digitalChannels.length} of ${digitalBits} digital` : "A1 + A2"}</Badge>
          <div className="ml-auto flex items-center gap-3"><span className="hidden text-xs text-muted-foreground sm:inline">{sampleRate} MS/s · {windowLabel(Number(durationMs))} live window</span>
            <DropdownMenu><DropdownMenuTrigger asChild><Button variant="ghost" size="sm" className="text-xs" aria-label="Stream settings" disabled={running || busy}>Stream<ChevronDown className="size-3" /></Button></DropdownMenuTrigger><DropdownMenuContent align="end" className="w-56">
               <DropdownMenuLabel>Stream settings</DropdownMenuLabel>
               <DropdownMenuSub><DropdownMenuSubTrigger>Inputs · {captureMode === "digital" ? "Digital" : "Analog"}</DropdownMenuSubTrigger><DropdownMenuSubContent><DropdownMenuRadioGroup value={captureMode} onValueChange={selectCaptureMode}><DropdownMenuRadioItem value="analog">Analog A1 + A2</DropdownMenuRadioItem><DropdownMenuRadioItem value="digital">Digital D0–D15</DropdownMenuRadioItem></DropdownMenuRadioGroup></DropdownMenuSubContent></DropdownMenuSub>
               <DropdownMenuSub><DropdownMenuSubTrigger>Sample rate · {sampleRate} MS/s</DropdownMenuSubTrigger><DropdownMenuSubContent><DropdownMenuRadioGroup value={sampleRate} onValueChange={setSampleRate}>{SAMPLE_RATES.map(option => <DropdownMenuRadioItem key={option.value} value={option.value}>{option.label}</DropdownMenuRadioItem>)}</DropdownMenuRadioGroup></DropdownMenuSubContent></DropdownMenuSub>
              <DropdownMenuSub><DropdownMenuSubTrigger>Live window · {windowLabel(Number(durationMs))}</DropdownMenuSubTrigger><DropdownMenuSubContent><DropdownMenuRadioGroup value={durationMs} onValueChange={setDurationMs}>{validWindowLengths.map(option => <DropdownMenuRadioItem key={option.value} value={option.value}>{option.label}</DropdownMenuRadioItem>)}</DropdownMenuRadioGroup></DropdownMenuSubContent></DropdownMenuSub>
              <DropdownMenuSeparator /><DropdownMenuItem onSelect={() => setSettingsOpen(true)}>Custom stream settings…</DropdownMenuItem>
            </DropdownMenuContent></DropdownMenu>
            <Button size="icon-sm" disabled={busy || (!running && !devices.length)} onClick={toggleStream} aria-label={pending === "start" ? "Starting stream" : pending === "stop" ? "Stopping stream" : running ? "Stop stream" : "Start stream"} aria-busy={busy} title={pending === "start" ? "Starting…" : pending === "stop" ? "Stopping…" : running ? "Stop stream" : "Start stream"}>
              {busy ? <LoaderCircle className="animate-spin" aria-hidden="true" /> : running ? <Square aria-hidden="true" /> : <Play aria-hidden="true" />}
              <span className="sr-only">{pending === "start" ? "Starting…" : pending === "stop" ? "Stopping…" : running ? "Stop" : "Start"}</span>
            </Button>
          </div>
        </header>
        <div className="flex h-12 shrink-0 items-center gap-3 border-b px-4">
          <DropdownMenu><DropdownMenuTrigger asChild><Button variant="outline" size="sm" className="text-xs" aria-label="View controls">{mode === "pan" ? "Pan" : "Window zoom"}<ChevronDown className="size-3" /></Button></DropdownMenuTrigger><DropdownMenuContent align="start"><DropdownMenuLabel>View</DropdownMenuLabel><DropdownMenuRadioGroup value={mode} onValueChange={value => { if (value === "pan" || value === "window") setMode(value); }}><DropdownMenuRadioItem value="pan">Pan</DropdownMenuRadioItem><DropdownMenuRadioItem value="window">Window zoom</DropdownMenuRadioItem></DropdownMenuRadioGroup><DropdownMenuSeparator /><DropdownMenuItem onSelect={fit}>Fit both traces</DropdownMenuItem></DropdownMenuContent></DropdownMenu>
          <div className="ml-auto flex items-center gap-2"><Label htmlFor="decode-format" className="text-xs text-muted-foreground">Decode as</Label><ScopeSelect id="decode-format" label="Decoded display format" className="w-28" value={format} onValueChange={value => setFormat(value as DisplayFormat)} options={[{ value: "hex", label: "Hex" }, { value: "ascii", label: "ASCII" }, { value: "decimal", label: "Decimal" }, { value: "binary", label: "Binary" }]} /></div>
        </div>
        {message && <div className="flex items-center justify-between gap-2 border-b border-destructive/20 bg-destructive/10 px-4 py-2 text-xs" role="status"><span>{message}</span><Button variant="ghost" size="icon-xs" aria-label="Dismiss message" onClick={() => setMessage("")}><X /></Button></div>}
        <main className={`flex min-h-0 flex-1 flex-col ${isDigital ? "overflow-y-auto" : ""}`}>
          {!isDigital && order.map(channel => <section key={channel} className="relative flex min-h-0 flex-1 flex-col border-b last:border-b-0" aria-label={`A${channel + 1} scope`}>
            <div className="pointer-events-none absolute left-[82px] top-2 z-10 flex items-center gap-2"><Badge variant="outline" className="h-5 rounded-sm px-1.5 text-[10px]" style={{ color: COLORS[channel], borderColor: COLORS[channel] + "55" }}>A{channel + 1}</Badge><span className="text-[10px] text-muted-foreground">{configs[channel].protocol === "off" ? "Analog" : names[configs[channel].protocol] ?? configs[channel].protocol}</span></div>
            <ScopeTrack id={channel} envelope={capture?.envelopes[channel] ?? EMPTY_ENVELOPE} sampleCount={capture?.sample_count ?? 0} rate={rate} duration={capture?.duration_s ?? Number(durationMs) / 1000} time={time} voltage={voltage[channel]} autoScale={autoYAxis[channel]} mode={mode} visible={true} digital={false} label={`A${channel + 1}`} color={COLORS[channel]} annotations={results[channel]?.annotations.map(a => ({ ...a, start_s: a.start_s + results[channel]!.origin_s - (capture?.origin_s ?? 0), end_s: a.end_s + results[channel]!.origin_s - (capture?.origin_s ?? 0) })) ?? []} format={format} threshold={Number(configs[channel].threshold)} onTime={value => setTime(limitTime(value, duration, rate))} onVoltage={value => { setAutoScale(channel, false); setVoltage(v => v.map((old, i) => i === channel ? value : old)); }} />
          </section>)}
          {isDigital && digitalChannels.map(channel => <section key={channel} className="relative flex min-h-[128px] flex-none flex-col border-b last:border-b-0" aria-label={`D${channel} logic trace`}>
            <div className="pointer-events-none absolute left-[82px] top-2 z-10 flex items-center gap-2"><Badge variant="outline" className="h-5 rounded-sm px-1.5 text-[10px]" style={{ color: digitalColors[channel % digitalColors.length], borderColor: digitalColors[channel % digitalColors.length] + "55" }}>D{channel}</Badge><span className="text-[10px] text-muted-foreground">Digital input</span></div>
            <ScopeTrack id={channel} label={`D${channel}`} color={digitalColors[channel % digitalColors.length]} digital envelope={capture?.digital_envelopes[channel] ?? EMPTY_ENVELOPE} sampleCount={capture?.sample_count ?? 0} rate={rate} duration={capture?.duration_s ?? Number(durationMs) / 1000} time={time} voltage={{ center: 0.5, division: 0.125 }} autoScale={false} mode={mode} visible={true} annotations={[]} format={format} threshold={0.5} onTime={value => setTime(limitTime(value, duration, rate))} onVoltage={() => {}} />
          </section>)}
          {isDigital && digitalChannels.length === 0 && <div className="flex flex-1 items-center justify-center text-xs text-muted-foreground">Select at least one digital channel in the sidebar.</div>}
        </main>
        <footer className="flex h-9 shrink-0 items-center gap-3 border-t px-4 text-[10px] text-muted-foreground"><span>{capture ? `${running ? "Live" : "Stopped"} · ${capture.total_samples.toLocaleString()} samples${capture.digital ? "" : "/ch"} · ${capture.samples_lost} lost · ${capture.samples_corrupt} corrupt` : "Scroll: time zoom · Middle-drag: pan time · Shift + scroll: voltage · Drag: select zoom window"}</span>{capture && <Badge variant="secondary" className="text-[9px]" title={capture.directory}>Stream logged</Badge>}<span className="ml-auto font-mono">{timeLabel((capture?.origin_s ?? 0) + time.start)} — {timeLabel((capture?.origin_s ?? 0) + time.start + time.span)}</span></footer>
      </SidebarInset>
    </SidebarProvider>
    <Dialog open={settingsOpen} onOpenChange={setSettingsOpen}><DialogContent><DialogHeader><DialogTitle>Stream settings</DialogTitle><DialogDescription>{captureMode === "digital" ? `All ${digitalBits} digital inputs stream until Stop. The live window stays on screen while the full packed stream is logged.` : "Both analog inputs stream until Stop. The live window stays on screen while the full stream is logged."}</DialogDescription></DialogHeader>

      <div className="grid grid-cols-2 gap-4"><div className="space-y-2"><Label htmlFor="sample-rate">Sample rate · MS/s</Label><Input id="sample-rate" type="number" min="0.001" max="125" step="1" value={sampleRate} onChange={e => setSampleRate(e.target.value)} /></div><div className="space-y-2"><Label htmlFor="duration">Live window · ms</Label><Input id="duration" type="number" min="0.001" step="1" value={durationMs} onChange={e => setDurationMs(e.target.value)} /></div></div>
      <DialogFooter><Button onClick={() => setSettingsOpen(false)}>Done</Button></DialogFooter>
    </DialogContent></Dialog>
    <Dialog open={advanced !== null} onOpenChange={open => { if (!open) setAdvanced(null); }}><DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-xl">
      <DialogHeader><DialogTitle>A{(advanced ?? 0) + 1} decoder options</DialogTitle><DialogDescription>Channel 0 is A1; channel 1 is A2. Set clock/data roles, custom rates, or decoder stacks here.</DialogDescription></DialogHeader>
      {advanced !== null && <><div className="space-y-2"><Label htmlFor="decoder-expression">Channel mapping and options</Label><Textarea id="decoder-expression" className="font-mono text-xs" value={configs[advanced].expression || decoderExpression(configs[advanced], advanced)} onChange={e => updateConfig(advanced, { expression: e.target.value })} /></div>
        <div className="space-y-2"><Label htmlFor="hysteresis">Hysteresis · V</Label><ScopeSelect id="hysteresis" label="Hysteresis" value={hysteresis} onValueChange={setHysteresis} options={[...new Set(["0", "0.01", "0.02", "0.05", "0.1", "0.2", "0.5", hysteresis])].map(value => ({ value, label: `${value} V` }))} /></div>
        <div className="flex items-center justify-between gap-4 rounded-lg border p-3"><Label htmlFor="differential" className="text-xs leading-relaxed">CAN-L on A1 / CAN-H on A2<br /><span className="font-normal text-muted-foreground">Decode the differential signal on A1; keep A2 as the companion trace</span></Label><Switch id="differential" checked={differential} onCheckedChange={checked => { setDifferential(checked); if (checked) { updateConfig(0, { threshold: "0.9" }); updateConfig(1, { protocol: "off", expression: "" }); } }} /></div>
        <Accordion type="single" collapsible><AccordionItem value="options"><AccordionTrigger className="text-xs">Supported channel roles and options</AccordionTrigger><AccordionContent><pre className="max-h-64 overflow-auto whitespace-pre-wrap text-[10px] leading-relaxed text-muted-foreground">{details}</pre></AccordionContent></AccordionItem></Accordion>
      </>}
      <DialogFooter><Button onClick={() => { setAdvanced(null); setRefresh(r => r + 1); }}>Apply</Button></DialogFooter>
    </DialogContent></Dialog>
  </TooltipProvider>;
}
