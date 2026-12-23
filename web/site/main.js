// A página só junta as peças: quem desenha é o Colibri, compilado para
// WebAssembly. Cada quadro é uma chamada a `draw` e uma cópia para o canvas.

const TEXT = {
  pt: {
    title: "Colibri: 3D sem placa de vídeo",
    lead: "Um renderizador 3D escrito do zero em Rust. Cada pixel desta cena é calculado no processador, sem placa de vídeo.",
    code: "Código no GitHub",
    language: "English",
    picture: "Cena 3D. Arraste ou use as setas para girar; role ou use mais e menos para aproximar.",
    stages: "Etapa do desenho",
    model: "Modelo",
    open: "Abrir .glb ou .obj",
    build: "Triângulo por triângulo",
    limit: "Quantos triângulos desenhar",
    play: "Montar devagar",
    light: "O que a luz vê",
    turn: "Direção",
    height: "Altura",
    size: "Tamanho do pixel",
    time: "Tempo do quadro",
    triangles: "Triângulos desenhados",
    culled: "De costas, descartados",
    pixels: "Pixels calculados",
    failed: "Não consegui abrir este arquivo: ",
    unsupported: "Este navegador não conseguiu iniciar a engine: ",
    models: ["Lanterna", "Abacate", "Bule", "Montanhas"],
    scales: ["Normal", "Dobro", "Enorme"],
    names: ["Arame", "Triângulos", "Distância", "Luz", "Final"],
    explain: [
      "Os vértices do modelo passam por uma matriz e viram pontos na tela. Os que ficam atrás da câmera são cortados aqui.",
      "Cada triângulo vira um conjunto de pixels. Os que estão de costas para a câmera são descartados antes disso.",
      "Cada pixel guarda a distância até a câmera. Só quem está na frente do que já foi desenhado pode ser pintado.",
      "O ângulo entre a superfície e a luz dá o brilho em cada vértice, e o triângulo espalha esse valor entre eles.",
      "Entram a textura, com correção de perspectiva, e a sombra. Um pixel está na sombra quando a luz vê outra coisa antes dele.",
    ],
  },
  en: {
    title: "Colibri: 3D without a graphics card",
    lead: "A 3D renderer written from scratch in Rust. Every pixel of this scene is computed on the processor, with no graphics card.",
    code: "Code on GitHub",
    language: "Português",
    picture: "3D scene. Drag or use the arrow keys to turn it; scroll or use plus and minus to zoom.",
    stages: "Drawing stage",
    model: "Model",
    open: "Open a .glb or .obj",
    build: "Triangle by triangle",
    limit: "How many triangles to draw",
    play: "Build it slowly",
    light: "What the light sees",
    turn: "Direction",
    height: "Height",
    size: "Pixel size",
    time: "Frame time",
    triangles: "Triangles drawn",
    culled: "Facing away, skipped",
    pixels: "Pixels computed",
    failed: "I could not open this file: ",
    unsupported: "This browser could not start the engine: ",
    models: ["Lantern", "Avocado", "Teapot", "Mountains"],
    scales: ["Normal", "Double", "Huge"],
    names: ["Wireframe", "Triangles", "Depth", "Light", "Final"],
    explain: [
      "The model's vertices go through a matrix and become points on the screen. Whatever is behind the camera is cut here.",
      "Each triangle becomes a set of pixels. The ones facing away from the camera are dropped before that.",
      "Each pixel remembers its distance to the camera. Only what is in front of the pixels already drawn may be painted.",
      "The angle between the surface and the light gives each vertex its brightness, and the triangle spreads it in between.",
      "Texture comes in, corrected for perspective, along with shadows. A pixel is in shadow when the light sees something else first.",
    ],
  },
};
const MODELS = ["lantern.glb", "avocado.glb", "teapot.obj", "mountains.obj"];
const SCALES = [1, 2, 9];
const FULL = 4; // a última etapa
const MAX_PIXELS = 700_000; // acima disso um quadro passa de 16 ms em máquinas comuns
const BUILD_SECONDS = 6;
const DEGREE = Math.PI / 180;

const $ = (selector) => document.querySelector(selector);
const picture = $("#picture");
const view = $("#view");
const message = $("#message");
const limit = $("#limit");
const turn = $("#turn");
const height = $("#height");
const calm = matchMedia("(prefers-reduced-motion: reduce)");

const query = new URLSearchParams(location.search);
let language = query.get("lang") ?? (navigator.language.startsWith("pt") ? "pt" : "en");
if (!TEXT[language]) language = "en";

const camera = { yaw: 0.65, pitch: -0.32, zoom: 0.95 };
let stage = FULL;
let scale = SCALES[0];
let engine; // as funções exportadas pelo módulo
let compiled; // o módulo, para recomeçar se um arquivo o derrubar
let current; // bytes do modelo aberto
let total = 0; // triângulos do quadro completo
let spinning = !calm.matches;
let building = 0; // quando começou a montagem lenta, ou 0
let dirty = true;
let thumbnailsDue = 0;
let times = [];

// --- engine ----------------------------------------------------------------

async function start() {
  engine = (await WebAssembly.instantiate(compiled)).exports;
}

/** Entrega um arquivo à engine. Devolve a mensagem de erro, ou `null`. */
async function load(bytes) {
  try {
    const at = engine.input(bytes.length);
    new Uint8Array(engine.memory.buffer, at, bytes.length).set(bytes);
    if (engine.load()) {
      current = bytes;
      return null;
    }
    const text = new Uint8Array(engine.memory.buffer, engine.error_pointer(), engine.error_length());
    return new TextDecoder().decode(text);
  } catch (error) {
    // Um arquivo muito estragado pode interromper o módulo no meio. Ele não é
    // mais confiável, então começa outro com o último modelo que funcionou.
    await start();
    if (current) await load(current);
    return String(error.message ?? error);
  }
}

function draw(width, height_, which, triangles) {
  const at = engine.draw(
    width, height_, camera.yaw, camera.pitch, camera.zoom,
    turn.value * DEGREE, height.value * DEGREE, which, triangles,
  );
  return new ImageData(new Uint8ClampedArray(engine.memory.buffer, at, width * height_ * 4), width, height_);
}

function paint(canvas, image) {
  if (canvas.width !== image.width || canvas.height !== image.height) {
    canvas.width = image.width;
    canvas.height = image.height;
  }
  canvas.getContext("2d").putImageData(image, 0, 0);
}

function pictureSize() {
  const box = view.getBoundingClientRect();
  let ratio = Math.min(devicePixelRatio, 2);
  ratio = Math.min(ratio, Math.sqrt(MAX_PIXELS / (box.width * box.height))) / scale;
  return [Math.max(1, Math.round(box.width * ratio)), Math.max(1, Math.round(box.height * ratio))];
}

const number = (value) => Math.round(value).toLocaleString(language === "pt" ? "pt-BR" : "en");

function frame(now) {
  requestAnimationFrame(frame);
  if (building) {
    const part = Math.min((now - building) / (BUILD_SECONDS * 1000), 1);
    // Começa devagar: os primeiros triângulos são os que dá para acompanhar.
    limit.value = 1000 * part ** 2;
    if (part === 1) building = 0;
    dirty = true;
  }
  if (spinning && !building) {
    camera.yaw += 0.0035;
    dirty = true;
  }
  if (dirty) {
    dirty = false;
    const share = limit.value / limit.max;
    const [width, height_] = pictureSize();
    const before = performance.now();
    const image = draw(width, height_, stage, share < 1 ? Math.round(total * share) : -1);
    times.push(performance.now() - before);
    paint(picture, image);
    if (share >= 1) total = engine.stat(3);
    if (stage === FULL) paintLight();
    if (times.length >= 12 || $("#time").textContent === "") showNumbers();
    // As miniaturas esperam a cena parar, ou atualizam de vez em quando.
    thumbnailsDue ||= now + (spinning ? 900 : 120);
  }
  if (thumbnailsDue && now >= thumbnailsDue) {
    thumbnailsDue = 0;
    showNumbers();
    paintThumbnails();
  }
}

function paintLight() {
  const side = engine.light_view_side();
  const bytes = new Uint8ClampedArray(engine.memory.buffer, engine.light_view(), side * side * 4);
  paint($("#light-view"), new ImageData(bytes, side, side));
}

function paintThumbnails() {
  document.querySelectorAll("#stages canvas").forEach((canvas, which) => {
    paint(canvas, draw(152, 114, which, -1));
  });
}

let counters = [0, 0, 0];
function showNumbers() {
  if (times.length) {
    // A mediana ignora o quadro em que o navegador fez outra coisa.
    const middle = times.sort((a, b) => a - b)[times.length >> 1];
    const digits = { minimumFractionDigits: 1, maximumFractionDigits: 1 };
    $("#time").textContent = `${middle.toLocaleString(language === "pt" ? "pt-BR" : "en", digits)} ms`;
    times = [];
    counters = [engine.stat(3), engine.stat(2), engine.stat(4)];
  }
  ["#triangles", "#culled", "#pixels"].forEach((id, i) => { $(id).textContent = number(counters[i]); });
}

// --- página ----------------------------------------------------------------

/** Grupo de botões de rádio; `extra` cria o que vem antes do nome. */
function choices(parent, name, count, selected, onChange, extra) {
  for (let i = 0; i < count; i++) {
    const label = document.createElement("label");
    const input = Object.assign(document.createElement("input"), { type: "radio", name, value: i, checked: i === selected });
    input.addEventListener("change", () => onChange(i));
    label.append(input, ...(extra ? [extra()] : []), document.createElement("span"));
    parent.append(label);
  }
}

function translate() {
  const text = TEXT[language];
  document.documentElement.lang = language === "pt" ? "pt-BR" : "en";
  document.title = text.title;
  document.querySelectorAll("[data-t]").forEach((node) => { node.textContent = text[node.dataset.t]; });
  $("#language").textContent = text.language;
  $("#language").lang = language === "pt" ? "en" : "pt-BR";
  picture.setAttribute("aria-label", text.picture);
  $("#light-view").setAttribute("aria-label", text.light);
  for (const [parent, names] of [["#stages", text.names], ["#models", text.models], ["#scales", text.scales]]) {
    document.querySelectorAll(`${parent} input[type=radio] ~ span`).forEach((span, i) => { span.textContent = names[i]; });
  }
  $("#explain").textContent = text.explain[stage];
  if (engine) showNumbers();
}

function settle() {
  spinning = false;
  dirty = true;
}

async function open(bytes) {
  const error = await load(bytes);
  message.textContent = error ? TEXT[language].failed + error : "";
  if (!error) {
    limit.value = limit.max;
    building = 0;
    camera.zoom = 0.95;
  }
  dirty = true;
  return !error;
}

async function openFile(file) {
  if (!file) return;
  if (await open(new Uint8Array(await file.arrayBuffer()))) {
    document.querySelectorAll("#models input[type=radio]").forEach((input) => { input.checked = false; });
  }
}

let wanted = 0;
async function openModel(index) {
  const ticket = ++wanted;
  const response = await fetch(`models/${MODELS[index]}`);
  if (!response.ok) throw new Error(`${response.status} ${MODELS[index]}`);
  const bytes = new Uint8Array(await response.arrayBuffer());
  if (ticket === wanted) await open(bytes); // o último clique vence
}

function chooseModel(index) {
  openModel(index).catch((error) => { message.textContent = TEXT[language].failed + error.message; });
}

function listen() {
  const pointers = new Map();
  picture.addEventListener("pointerdown", (event) => {
    picture.setPointerCapture(event.pointerId);
    pointers.set(event.pointerId, [event.clientX, event.clientY]);
    settle();
  });
  picture.addEventListener("pointermove", (event) => {
    const last = pointers.get(event.pointerId);
    if (!last) return;
    const spread = () => {
      const [a, b] = [...pointers.values()];
      return Math.hypot(a[0] - b[0], a[1] - b[1]);
    };
    const before = pointers.size === 2 ? spread() : 0;
    pointers.set(event.pointerId, [event.clientX, event.clientY]);
    if (pointers.size === 2) {
      zoom(before / Math.max(spread(), 1));
    } else if (pointers.size === 1) {
      orbit((event.clientX - last[0]) * -0.008, (event.clientY - last[1]) * -0.006);
    }
  });
  for (const name of ["pointerup", "pointercancel"]) {
    picture.addEventListener(name, (event) => pointers.delete(event.pointerId));
  }
  picture.addEventListener("wheel", (event) => {
    event.preventDefault();
    zoom(Math.exp(event.deltaY * 0.0012));
  }, { passive: false });
  picture.addEventListener("keydown", (event) => {
    const step = {
      ArrowLeft: () => orbit(0.12, 0), ArrowRight: () => orbit(-0.12, 0),
      ArrowUp: () => orbit(0, -0.08), ArrowDown: () => orbit(0, 0.08),
      "+": () => zoom(0.9), "=": () => zoom(0.9), "-": () => zoom(1.1),
    }[event.key];
    if (!step) return;
    event.preventDefault();
    step();
  });

  for (const input of [turn, height]) input.addEventListener("input", settle);
  limit.addEventListener("input", () => { building = 0; settle(); });
  $("#play").addEventListener("click", () => { building = performance.now(); settle(); });
  $("#language").addEventListener("click", () => {
    language = language === "pt" ? "en" : "pt";
    query.set("lang", language);
    history.replaceState(null, "", `?${query}`);
    translate();
  });
  $("#file").addEventListener("change", (event) => {
    openFile(event.target.files[0]);
    event.target.value = "";
  });

  addEventListener("dragover", (event) => { event.preventDefault(); view.classList.add("over"); });
  addEventListener("dragleave", (event) => { if (!event.relatedTarget) view.classList.remove("over"); });
  addEventListener("drop", (event) => {
    event.preventDefault();
    view.classList.remove("over");
    openFile(event.dataTransfer.files[0]);
  });
  new ResizeObserver(() => { dirty = true; }).observe(view);
}

function orbit(yaw, pitch) {
  camera.yaw += yaw;
  camera.pitch = Math.min(Math.max(camera.pitch + pitch, -1.5), -0.02);
  settle();
}

function zoom(factor) {
  camera.zoom = Math.min(Math.max(camera.zoom * factor, 0.3), 3);
  settle();
}

const canvas = () => document.createElement("canvas");
choices($("#stages"), "stage", 5, stage, (i) => {
  stage = i;
  $("#explain").textContent = TEXT[language].explain[i];
  dirty = true;
}, canvas);
choices($("#models .choices"), "model", MODELS.length, 0, chooseModel);
choices($("#scales .choices"), "scale", SCALES.length, 0, (i) => { scale = SCALES[i]; dirty = true; });
translate();

try {
  const response = await fetch("colibri.wasm");
  if (!response.ok) throw new Error(`${response.status} colibri.wasm`);
  compiled = await WebAssembly.compile(await response.arrayBuffer());
  await start();
  await openModel(0);
  listen();
  requestAnimationFrame(frame);
} catch (error) {
  message.textContent = TEXT[language].unsupported + error.message;
}
