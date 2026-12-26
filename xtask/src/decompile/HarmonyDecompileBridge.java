// Read-only headless decompilation bridge for EU4 Harmony (`cargo xtask decompile`).
// @category Harmony

import com.google.gson.Gson;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonObject;
import com.google.gson.JsonParser;

import ghidra.app.cmd.function.ApplyFunctionSignatureCmd;
import ghidra.app.cmd.function.FunctionRenameOption;
import ghidra.app.decompiler.ClangLabelToken;
import ghidra.app.decompiler.ClangLine;
import ghidra.app.decompiler.ClangNode;
import ghidra.app.decompiler.ClangStatement;
import ghidra.app.decompiler.ClangToken;
import ghidra.app.decompiler.ClangTokenGroup;
import ghidra.app.decompiler.DecompInterface;
import ghidra.app.decompiler.DecompileOptions;
import ghidra.app.decompiler.DecompileResults;
import ghidra.app.decompiler.DecompiledFunction;
import ghidra.app.decompiler.PrettyPrinter;
import ghidra.app.decompiler.component.DecompilerUtils;
import ghidra.app.util.headless.HeadlessScript;
import ghidra.program.model.address.Address;
import ghidra.program.model.data.ArrayDataType;
import ghidra.program.model.data.BooleanDataType;
import ghidra.program.model.data.CategoryPath;
import ghidra.program.model.data.CharDataType;
import ghidra.program.model.data.DataType;
import ghidra.program.model.data.DataTypeConflictHandler;
import ghidra.program.model.data.DataTypeManager;
import ghidra.program.model.data.DataUtilities;
import ghidra.program.model.data.DoubleDataType;
import ghidra.program.model.data.EnumDataType;
import ghidra.program.model.data.FloatDataType;
import ghidra.program.model.data.FunctionDefinitionDataType;
import ghidra.program.model.data.IntegerDataType;
import ghidra.program.model.data.LongLongDataType;
import ghidra.program.model.data.ParameterDefinition;
import ghidra.program.model.data.ParameterDefinitionImpl;
import ghidra.program.model.data.PointerDataType;
import ghidra.program.model.data.ShortDataType;
import ghidra.program.model.data.SignedByteDataType;
import ghidra.program.model.data.Structure;
import ghidra.program.model.data.StructureDataType;
import ghidra.program.model.data.TypedefDataType;
import ghidra.program.model.data.Undefined8DataType;
import ghidra.program.model.data.UnsignedCharDataType;
import ghidra.program.model.data.UnsignedIntegerDataType;
import ghidra.program.model.data.UnsignedLongLongDataType;
import ghidra.program.model.data.UnsignedShortDataType;
import ghidra.program.model.data.VoidDataType;
import ghidra.program.model.listing.Function;
import ghidra.program.model.listing.Instruction;
import ghidra.program.model.listing.Parameter;
import ghidra.program.model.mem.MemoryBlock;
import ghidra.program.model.pcode.FunctionPrototype;
import ghidra.program.model.pcode.HighSymbol;
import ghidra.program.model.pcode.PcodeOp;
import ghidra.program.model.symbol.IllegalCharCppTransformer;
import ghidra.program.model.symbol.SourceType;
import ghidra.program.model.symbol.Symbol;
import ghidra.util.task.TaskMonitorAdapter;

import java.io.BufferedReader;
import java.io.BufferedWriter;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.nio.file.AtomicMoveNotSupportedException;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.security.MessageDigest;
import java.time.Instant;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

public final class HarmonyDecompileBridge extends HeadlessScript {
    private static final Gson GSON = new Gson();
    private static final long DEFAULT_IDLE_TIMEOUT_MS = 15L * 60L * 1000L;
    private static final int DEFAULT_TIMEOUT_SECONDS = 60;
    private static final CategoryPath HARMONY_CATEGORY = new CategoryPath("/Harmony");

    private DecompInterface decompiler;
    private String activeOverlayHash = "";
    private final Map<String, DataType> activeOverlayTypes = new HashMap<>();
    private final Map<Long, JsonObject> activeOverlayFunctions = new HashMap<>();

    @Override
    public void run() throws Exception {
        String[] args = getScriptArgs();
        if (args.length != 1) {
            throw new IllegalArgumentException("HarmonyDecompileBridge expects one config file path argument");
        }
        Path configPath = Path.of(args[0]);
        JsonObject config = JsonParser.parseString(Files.readString(configPath, StandardCharsets.UTF_8)).getAsJsonObject();
        String mode = requireString(config, "mode");

        // Close HeadlessScript's default outer transaction so overlay and temporary
        // override transactions are top-level and support immediate rollback/undo.
        end(false);
        initDecompiler();
        try {
            if ("oneshot".equals(mode)) {
                runOneshot(config);
            } else if ("daemon".equals(mode)) {
                runDaemon(config);
            } else {
                throw new IllegalArgumentException("Unknown bridge mode: " + mode);
            }
        } finally {
            try {
                clearOverlay();
            } catch (Exception ignored) {
            }
            if (decompiler != null) {
                decompiler.dispose();
            }
        }
    }

    private void initDecompiler() {
        DecompileOptions options = new DecompileOptions();
        options.grabFromProgram(currentProgram);
        options.setMaxInstructions(Integer.MAX_VALUE);
        decompiler = new DecompInterface();
        decompiler.setOptions(options);
        decompiler.toggleCCode(true);
        decompiler.toggleSyntaxTree(true);
        decompiler.toggleJumpLoads(true);
        if (!decompiler.openProgram(currentProgram)) {
            throw new IllegalStateException("Ghidra decompiler could not open " + currentProgram.getName());
        }
    }

    private void runOneshot(JsonObject config) throws Exception {
        Path outputFile = Path.of(requireString(config, "output_file"));
        int timeoutSeconds = config.has("timeout_seconds") && !config.get("timeout_seconds").isJsonNull()
            ? config.get("timeout_seconds").getAsInt()
            : DEFAULT_TIMEOUT_SECONDS;
        if (config.has("overlay") && config.get("overlay").isJsonObject()) {
            applyOverlay(config.getAsJsonObject("overlay"));
        }
        JsonArray requests = config.getAsJsonArray("requests");
        JsonObject response = handleDecompileBatch(requests, timeoutSeconds);
        atomicWrite(outputFile, GSON.toJson(response) + "\n");
    }

    private void runDaemon(JsonObject config) throws Exception {
        Path serverFile = Path.of(requireString(config, "server_file"));
        String expectedToken = requireString(config, "token");
        String bridgeHash = config.has("bridge_hash") && !config.get("bridge_hash").isJsonNull()
            ? config.get("bridge_hash").getAsString()
            : null;
        long idleTimeoutMs = config.has("idle_timeout_ms") && !config.get("idle_timeout_ms").isJsonNull()
            ? config.get("idle_timeout_ms").getAsLong()
            : DEFAULT_IDLE_TIMEOUT_MS;
        long myPid = ProcessHandle.current().pid();
        byte[] expectedTokenBytes = expectedToken.getBytes(StandardCharsets.UTF_8);

        try (ServerSocket server = new ServerSocket(0, 16, InetAddress.getByName("127.0.0.1"))) {
            server.setSoTimeout(1000);

            JsonObject descriptor = new JsonObject();
            descriptor.addProperty("pid", myPid);
            descriptor.addProperty("port", server.getLocalPort());
            descriptor.addProperty("token", expectedToken);
            descriptor.addProperty("image_base_hex", imageBaseHex());
            descriptor.addProperty("program", currentProgram.getName());
            descriptor.addProperty("started_at_unix", Instant.now().getEpochSecond());
            if (bridgeHash != null) {
                descriptor.addProperty("bridge_hash", bridgeHash);
            }
            atomicWrite(serverFile, GSON.toJson(descriptor) + "\n");
            println("HarmonyDecompileBridge daemon listening on 127.0.0.1:" + server.getLocalPort());

            long lastActivity = System.currentTimeMillis();
            boolean running = true;
            while (running && !monitor.isCancelled()) {
                Socket client;
                try {
                    client = server.accept();
                } catch (SocketTimeoutException timeout) {
                    if (System.currentTimeMillis() - lastActivity >= idleTimeoutMs) {
                        println("HarmonyDecompileBridge idle timeout reached; shutting down");
                        break;
                    }
                    continue;
                }

                try (Socket conn = client;
                     BufferedReader reader = new BufferedReader(new InputStreamReader(conn.getInputStream(), StandardCharsets.UTF_8));
                     BufferedWriter writer = new BufferedWriter(new OutputStreamWriter(conn.getOutputStream(), StandardCharsets.UTF_8))) {
                    conn.setSoTimeout(30_000);
                    String line = reader.readLine();
                    if (line == null || line.isBlank()) {
                        continue;
                    }
                    JsonObject req = JsonParser.parseString(line).getAsJsonObject();
                    String provided = req.has("token") && !req.get("token").isJsonNull() ? req.get("token").getAsString() : "";
                    if (!MessageDigest.isEqual(expectedTokenBytes, provided.getBytes(StandardCharsets.UTF_8))) {
                        JsonObject denied = new JsonObject();
                        denied.addProperty("ok", false);
                        denied.addProperty("error", "unauthorized");
                        writer.write(GSON.toJson(denied) + "\n");
                        writer.flush();
                        continue;
                    }

                    lastActivity = System.currentTimeMillis();
                    String op = req.has("op") && !req.get("op").isJsonNull() ? req.get("op").getAsString() : "";
                    JsonObject reply;
                    switch (op) {
                        case "ping" -> {
                            reply = new JsonObject();
                            reply.addProperty("ok", true);
                            reply.addProperty("pid", myPid);
                            reply.addProperty("program", currentProgram.getName());
                            reply.addProperty("image_base_hex", imageBaseHex());
                            reply.addProperty("overlay_hash", activeOverlayHash);
                            if (bridgeHash != null) {
                                reply.addProperty("bridge_hash", bridgeHash);
                            }
                        }
                        case "shutdown" -> {
                            reply = new JsonObject();
                            reply.addProperty("ok", true);
                            running = false;
                        }
                        case "decompile" -> {
                            String syncError = syncOverlayFromRequest(req);
                            if (syncError != null) {
                                reply = new JsonObject();
                                reply.addProperty("ok", false);
                                reply.addProperty("error", syncError);
                                reply.addProperty("overlay_hash", activeOverlayHash);
                            } else {
                                int timeoutSeconds = req.has("timeout_seconds") && !req.get("timeout_seconds").isJsonNull()
                                    ? req.get("timeout_seconds").getAsInt()
                                    : DEFAULT_TIMEOUT_SECONDS;
                                JsonArray requests = req.getAsJsonArray("requests");
                                reply = handleDecompileBatch(requests, timeoutSeconds);
                                reply.addProperty("overlay_hash", activeOverlayHash);
                            }
                            lastActivity = System.currentTimeMillis();
                        }
                        default -> {
                            reply = new JsonObject();
                            reply.addProperty("ok", false);
                            reply.addProperty("error", "unknown op: " + op);
                        }
                    }
                    writer.write(GSON.toJson(reply) + "\n");
                    writer.flush();
                } catch (Exception clientError) {
                    println("HarmonyDecompileBridge request error: " + clientError.getMessage());
                }
            }
        } finally {
            removeServerFileIfOwned(serverFile, myPid);
        }
    }

    private String syncOverlayFromRequest(JsonObject req) {
        String desiredHash = req.has("overlay_hash") && !req.get("overlay_hash").isJsonNull()
            ? req.get("overlay_hash").getAsString()
            : "";
        if (desiredHash.equals(activeOverlayHash)) {
            return null;
        }
        try {
            if (desiredHash.isEmpty()) {
                clearOverlay();
                return null;
            }
            if (!req.has("overlay") || !req.get("overlay").isJsonObject()) {
                return "overlay_mismatch";
            }
            applyOverlay(req.getAsJsonObject("overlay"));
            return null;
        } catch (Exception e) {
            return "failed applying type overlay: " + (e.getMessage() == null ? e.toString() : e.getMessage());
        }
    }

    private void clearOverlay() throws Exception {
        // Because applyOverlay is the only committed transaction in the daemon
        // (transient recoveries and query overrides always roll back), the undo
        // stack depth is at most 1 and never hits Ghidra's undo ring limit.
        while (currentProgram.canUndo()) {
            currentProgram.undo();
        }
        activeOverlayTypes.clear();
        activeOverlayFunctions.clear();
        activeOverlayHash = "";
        if (decompiler != null) {
            decompiler.flushCache();
        }
    }

    private void applyOverlay(JsonObject overlay) throws Exception {
        clearOverlay();
        String newHash = overlay.has("hash") && !overlay.get("hash").isJsonNull()
            ? overlay.get("hash").getAsString()
            : "";

        int tx = currentProgram.startTransaction("Harmony type overlay");
        boolean committed = false;
        try {
            DataTypeManager dtm = currentProgram.getDataTypeManager();
            Address imageBase = currentProgram.getImageBase();

            // Pass 1: enums and empty struct shells so pointer cycles resolve cleanly.
            if (overlay.has("enums") && overlay.get("enums").isJsonArray()) {
                for (JsonElement elem : overlay.getAsJsonArray("enums")) {
                    JsonObject obj = elem.getAsJsonObject();
                    String name = requireString(obj, "name");
                    int size = obj.get("size").getAsInt();
                    EnumDataType ed = new EnumDataType(HARMONY_CATEGORY, name, size, dtm);
                    for (JsonElement ve : obj.getAsJsonArray("values")) {
                        JsonObject v = ve.getAsJsonObject();
                        ed.add(requireString(v, "name"), v.get("value").getAsLong());
                    }
                    DataType added = dtm.addDataType(ed, DataTypeConflictHandler.REPLACE_HANDLER);
                    activeOverlayTypes.put(name, added);
                }
            }
            if (overlay.has("structs") && overlay.get("structs").isJsonArray()) {
                for (JsonElement elem : overlay.getAsJsonArray("structs")) {
                    JsonObject obj = elem.getAsJsonObject();
                    String name = requireString(obj, "name");
                    int size = obj.get("size").getAsInt();
                    StructureDataType shell = new StructureDataType(HARMONY_CATEGORY, name, size, dtm);
                    DataType added = dtm.addDataType(shell, DataTypeConflictHandler.REPLACE_HANDLER);
                    activeOverlayTypes.put(name, added);
                }
            }

            // Pass 2: typedefs (already topologically ordered by Rust).
            if (overlay.has("typedefs") && overlay.get("typedefs").isJsonArray()) {
                for (JsonElement elem : overlay.getAsJsonArray("typedefs")) {
                    JsonObject obj = elem.getAsJsonObject();
                    String name = requireString(obj, "name");
                    DataType target = resolveWireType(obj.getAsJsonObject("target"), dtm);
                    TypedefDataType td = new TypedefDataType(HARMONY_CATEGORY, name, target, dtm);
                    DataType added = dtm.addDataType(td, DataTypeConflictHandler.REPLACE_HANDLER);
                    activeOverlayTypes.put(name, added);
                }
            }

            // Pass 3: struct fields (topologically ordered for value-embedded structs).
            if (overlay.has("structs") && overlay.get("structs").isJsonArray()) {
                for (JsonElement elem : overlay.getAsJsonArray("structs")) {
                    JsonObject obj = elem.getAsJsonObject();
                    String name = requireString(obj, "name");
                    Structure struct = (Structure) activeOverlayTypes.get(name);
                    if (struct == null) {
                        continue;
                    }
                    for (JsonElement fe : obj.getAsJsonArray("fields")) {
                        JsonObject f = fe.getAsJsonObject();
                        int offset = f.get("offset").getAsInt();
                        String fname = requireString(f, "name");
                        DataType fdt = resolveWireType(f.getAsJsonObject("type"), dtm);
                        String comment = f.has("comment") && !f.get("comment").isJsonNull()
                            ? f.get("comment").getAsString()
                            : null;
                        struct.replaceAtOffset(offset, fdt, fdt.getLength(), fname, comment);
                    }
                }
            }

            // Pass 4: globals.
            if (overlay.has("globals") && overlay.get("globals").isJsonArray()) {
                for (JsonElement elem : overlay.getAsJsonArray("globals")) {
                    JsonObject g = elem.getAsJsonObject();
                    long rva = g.get("rva").getAsLong();
                    String name = requireString(g, "name");
                    Address addr = imageBase.add(rva);
                    if (currentProgram.getMemory().getBlock(addr) == null) {
                        continue;
                    }
                    DataType gdt = resolveWireType(g.getAsJsonObject("type"), dtm);
                    try {
                        DataUtilities.createData(currentProgram, addr, gdt, -1, DataUtilities.ClearDataMode.CLEAR_ALL_CONFLICT_DATA);
                    } catch (Exception dataErr) {
                        println("HarmonyDecompileBridge global data warning at 0x" + Long.toHexString(rva) + ": " + dataErr.getMessage());
                    }
                    Symbol sym = currentProgram.getSymbolTable().createLabel(addr, name, SourceType.USER_DEFINED);
                    if (sym != null) {
                        sym.setPrimary();
                    }
                }
            }

            // Pass 5: functions.
            if (overlay.has("functions") && overlay.get("functions").isJsonArray()) {
                for (JsonElement elem : overlay.getAsJsonArray("functions")) {
                    JsonObject f = elem.getAsJsonObject();
                    long rva = f.get("rva").getAsLong();
                    activeOverlayFunctions.put(rva, f);
                    Address addr = imageBase.add(rva);
                    Function fn = getFunctionAt(addr);
                    if (fn == null || fn.isExternal()) {
                        println("HarmonyDecompileBridge function overlay deferred (not pre-analyzed) at 0x" + Long.toHexString(rva));
                        continue;
                    }
                    applyOverlayFunctionSignature(fn, f, dtm);
                }
            }

            committed = true;
        } finally {
            currentProgram.endTransaction(tx, committed);
            if (!committed) {
                activeOverlayTypes.clear();
                activeOverlayFunctions.clear();
                activeOverlayHash = "";
            }
        }
        activeOverlayHash = newHash;
        decompiler.flushCache();
    }

    private void applyOverlayFunctionSignature(Function fn, JsonObject f, DataTypeManager dtm) {
        String name = requireString(f, "name");
        DataType retType = resolveWireType(f.getAsJsonObject("return_type"), dtm);
        JsonArray paramsArr = f.getAsJsonArray("params");
        ParameterDefinition[] pdefs = new ParameterDefinition[paramsArr.size()];
        for (int i = 0; i < paramsArr.size(); i++) {
            JsonObject p = paramsArr.get(i).getAsJsonObject();
            pdefs[i] = new ParameterDefinitionImpl(requireString(p, "name"), resolveWireType(p.getAsJsonObject("type"), dtm), null);
        }
        FunctionDefinitionDataType fdef = new FunctionDefinitionDataType(HARMONY_CATEGORY, name, dtm);
        applyCallingConvention(fdef, fn);
        fdef.setReturnType(retType);
        fdef.setArguments(pdefs);
        fdef.setVarArgs(fn.hasVarArgs());
        ApplyFunctionSignatureCmd cmd = new ApplyFunctionSignatureCmd(fn.getEntryPoint(), fdef, SourceType.USER_DEFINED, true, FunctionRenameOption.RENAME);
        if (!cmd.applyTo(currentProgram, monitor)) {
            println("HarmonyDecompileBridge function signature warning for " + name + ": " + cmd.getStatusMsg());
        }
    }

    private DataType resolveWireType(JsonObject typeObj, DataTypeManager dtm) {
        String kind = requireString(typeObj, "kind");
        return switch (kind) {
            case "primitive" -> resolvePrimitive(requireString(typeObj, "name"));
            case "named" -> {
                String name = requireString(typeObj, "name");
                DataType dt = activeOverlayTypes.get(name);
                if (dt == null) {
                    throw new IllegalArgumentException("Unknown overlay type: " + name);
                }
                yield dt;
            }
            case "pointer" -> {
                DataType inner = resolveWireType(typeObj.getAsJsonObject("inner"), dtm);
                yield new PointerDataType(inner, dtm);
            }
            case "array" -> {
                DataType inner = resolveWireType(typeObj.getAsJsonObject("inner"), dtm);
                int count = typeObj.get("count").getAsInt();
                yield new ArrayDataType(inner, count, inner.getLength(), dtm);
            }
            default -> throw new IllegalArgumentException("Unknown wire type kind: " + kind);
        };
    }

    private static DataType resolvePrimitive(String name) {
        return switch (name) {
            case "void" -> VoidDataType.dataType;
            case "bool" -> BooleanDataType.dataType;
            case "char" -> CharDataType.dataType;
            case "i8" -> SignedByteDataType.dataType;
            case "u8" -> UnsignedCharDataType.dataType;
            case "i16" -> ShortDataType.dataType;
            case "u16" -> UnsignedShortDataType.dataType;
            case "i32" -> IntegerDataType.dataType;
            case "u32" -> UnsignedIntegerDataType.dataType;
            case "i64", "isize" -> LongLongDataType.dataType;
            case "u64", "usize" -> UnsignedLongLongDataType.dataType;
            case "f32" -> FloatDataType.dataType;
            case "f64" -> DoubleDataType.dataType;
            default -> throw new IllegalArgumentException("Unknown primitive type: " + name);
        };
    }

    private JsonObject handleDecompileBatch(JsonArray requests, int timeoutSeconds) {
        JsonArray results = new JsonArray();
        if (requests != null) {
            for (JsonElement elem : requests) {
                try {
                    JsonObject item = elem.getAsJsonObject();
                    long rva = item.get("rva").getAsLong();
                    if (rva < 0) {
                        results.add(failResult(0L, "RVA is out of range", List.of(), false));
                        continue;
                    }
                    Long pdataStart = item.has("pdata_start") && !item.get("pdata_start").isJsonNull()
                        ? item.get("pdata_start").getAsLong()
                        : null;
                    boolean allowTransientRecovery = item.has("allow_transient_recovery")
                        && !item.get("allow_transient_recovery").isJsonNull()
                        && item.get("allow_transient_recovery").getAsBoolean();
                    JsonObject queryOverride = item.has("override") && item.get("override").isJsonObject()
                        ? item.getAsJsonObject("override")
                        : null;
                    results.add(decompileOne(rva, pdataStart, allowTransientRecovery, queryOverride, timeoutSeconds));
                } catch (Exception e) {
                    String msg = e.getMessage() == null ? e.toString() : e.getMessage();
                    results.add(failResult(0L, "invalid decompile request: " + msg, List.of(), false));
                }
            }
        }
        JsonObject response = new JsonObject();
        response.addProperty("ok", true);
        response.addProperty("image_base_hex", imageBaseHex());
        response.add("results", results);
        return response;
    }

    private JsonObject decompileOne(long rva, Long pdataStart, boolean allowTransientRecovery, JsonObject queryOverride, int timeoutSeconds) {
        List<String> warnings = new ArrayList<>();
        try {
            Address imageBase = currentProgram.getImageBase();
            Address requestedAddr = imageBase.add(rva);
            MemoryBlock block = currentProgram.getMemory().getBlock(requestedAddr);
            if (block == null) {
                return failResult(rva, "RVA 0x" + Long.toHexString(rva) + " is outside mapped memory", warnings, false);
            }

            Function fn = lookupExistingFunction(imageBase, requestedAddr, pdataStart);
            if (fn != null) {
                if (fn.isExternal() || fn.getBody().isEmpty()) {
                    return failResult(rva, "function at 0x" + Long.toHexString(fn.getEntryPoint().subtract(imageBase)) + " is external or has an empty body", warnings, false);
                }
                if (queryOverride != null) {
                    return decompileWithTemporaryOverride(fn, imageBase, requestedAddr, rva, queryOverride, timeoutSeconds, warnings);
                }
                return runDecompileAndFormat(fn, imageBase, requestedAddr, rva, timeoutSeconds, warnings);
            }

            if (!allowTransientRecovery) {
                return failResult(rva, "no function found at or containing RVA 0x" + Long.toHexString(rva), warnings, true);
            }

            return decompileTransientlyRecovered(imageBase, requestedAddr, rva, pdataStart, queryOverride, timeoutSeconds, warnings);
        } catch (Exception e) {
            return failResult(rva, e.getMessage() == null ? e.toString() : e.getMessage(), warnings, false);
        }
    }

    private JsonObject decompileTransientlyRecovered(
            Address imageBase,
            Address requestedAddr,
            long rva,
            Long pdataStart,
            JsonObject queryOverride,
            int timeoutSeconds,
            List<String> warnings) {
        Address startAddr = pdataStart != null ? imageBase.add(pdataStart.longValue()) : requestedAddr;
        MemoryBlock startBlock = currentProgram.getMemory().getBlock(startAddr);
        if (startBlock == null || !startBlock.isExecute() || !startBlock.isInitialized()) {
            return failResult(rva, "no function found at or containing RVA 0x" + Long.toHexString(rva), warnings, false);
        }

        // Scope transient recovery inside a rolled-back transaction so it never
        // consumes entries in Ghidra's bounded undo stack or mutates the daemon.
        int tx = currentProgram.startTransaction("Harmony transient function recovery");
        try {
            if (getInstructionAt(startAddr) == null && getInstructionContaining(startAddr) == null && getDataAt(startAddr) == null) {
                disassemble(startAddr);
            }
            Function fn = null;
            if (getInstructionAt(startAddr) != null) {
                fn = getFunctionAt(startAddr);
                if (fn == null) {
                    fn = createFunction(startAddr, null);
                }
                if (fn == null) {
                    fn = getFunctionContaining(startAddr);
                }
            }
            if (fn == null || fn.isExternal() || fn.getBody().isEmpty()) {
                return failResult(rva, "no function found at or containing RVA 0x" + Long.toHexString(rva), warnings, false);
            }
            warnings.add("function was not pre-identified by auto-analysis; transiently decoded on demand");

            DataTypeManager dtm = currentProgram.getDataTypeManager();
            long entryRva = fn.getEntryPoint().subtract(imageBase);
            JsonObject overlayFn = activeOverlayFunctions.get(entryRva);
            if (overlayFn != null) {
                applyOverlayFunctionSignature(fn, overlayFn, dtm);
            }
            if (queryOverride != null) {
                FunctionPrototype inferredProto = inferPrototypeIfNeeded(fn, queryOverride, timeoutSeconds);
                applyTemporaryOverride(fn, queryOverride, inferredProto, dtm);
            }
            decompiler.flushCache();
            return runDecompileAndFormat(fn, imageBase, requestedAddr, rva, timeoutSeconds, warnings);
        } catch (Exception e) {
            return failResult(rva, "transient function recovery failed: " + (e.getMessage() == null ? e.toString() : e.getMessage()), warnings, false);
        } finally {
            currentProgram.endTransaction(tx, false);
            decompiler.flushCache();
        }
    }

    private JsonObject decompileWithTemporaryOverride(
            Function fn,
            Address imageBase,
            Address requestedAddr,
            long rva,
            JsonObject queryOverride,
            int timeoutSeconds,
            List<String> warnings) {
        DataTypeManager dtm = currentProgram.getDataTypeManager();
        FunctionPrototype inferredProto = inferPrototypeIfNeeded(fn, queryOverride, timeoutSeconds);

        int tx = currentProgram.startTransaction("Harmony temporary query override");
        try {
            applyTemporaryOverride(fn, queryOverride, inferredProto, dtm);
            decompiler.flushCache();
            return runDecompileAndFormat(fn, imageBase, requestedAddr, rva, timeoutSeconds, warnings);
        } catch (Exception e) {
            return failResult(rva, "failed applying temporary --type/--sig override: " + (e.getMessage() == null ? e.toString() : e.getMessage()), warnings, false);
        } finally {
            currentProgram.endTransaction(tx, false);
            decompiler.flushCache();
        }
    }

    private FunctionPrototype inferPrototypeIfNeeded(Function fn, JsonObject queryOverride, int timeoutSeconds) {
        if (queryOverride.has("full_params")) {
            return null;
        }
        int maxIndex = 0;
        if (queryOverride.has("param_overrides") && queryOverride.get("param_overrides").isJsonArray()) {
            for (JsonElement elem : queryOverride.getAsJsonArray("param_overrides")) {
                maxIndex = Math.max(maxIndex, elem.getAsJsonObject().get("index").getAsInt());
            }
        }
        // Whenever the signature is not already USER_DEFINED (or has fewer DB
        // params than requested), pre-decompile so partial `--type` overrides
        // (including `--type return=...`) keep all inferred parameters intact.
        if (fn.getSignatureSource() != SourceType.USER_DEFINED || fn.getParameterCount() < maxIndex) {
            DecompileResults pre = decompiler.decompileFunction(fn, timeoutSeconds, new TaskMonitorAdapter());
            if (pre.decompileCompleted() && pre.getHighFunction() != null) {
                return pre.getHighFunction().getFunctionPrototype();
            }
        }
        return null;
    }

    private void applyTemporaryOverride(Function fn, JsonObject queryOverride, FunctionPrototype inferredProto, DataTypeManager dtm) {
        String targetName = queryOverride.has("name") && !queryOverride.get("name").isJsonNull()
            ? queryOverride.get("name").getAsString()
            : fn.getName();
        FunctionRenameOption renameOpt = queryOverride.has("name") && !queryOverride.get("name").isJsonNull()
            ? FunctionRenameOption.RENAME
            : FunctionRenameOption.NO_CHANGE;

        DataType retType;
        if (queryOverride.has("return_type") && queryOverride.get("return_type").isJsonObject()) {
            retType = resolveWireType(queryOverride.getAsJsonObject("return_type"), dtm);
        } else if (inferredProto != null && inferredProto.getReturnType() != null) {
            retType = inferredProto.getReturnType();
        } else {
            retType = fn.getReturnType();
        }

        List<ParameterDefinition> params = new ArrayList<>();
        if (queryOverride.has("full_params") && queryOverride.get("full_params").isJsonArray()) {
            for (JsonElement elem : queryOverride.getAsJsonArray("full_params")) {
                JsonObject p = elem.getAsJsonObject();
                params.add(new ParameterDefinitionImpl(requireString(p, "name"), resolveWireType(p.getAsJsonObject("type"), dtm), null));
            }
        } else {
            List<Parameter> dbExplicit = new ArrayList<>();
            for (Parameter p : fn.getParameters()) {
                // `__thiscall` is normalized to `__fastcall` below, so keep an
                // explicit `this` slot as param_1 while skipping hidden return
                // storage pointers that Ghidra auto-generates.
                if (p.isAutoParameter() && !"this".equals(p.getName())) {
                    continue;
                }
                dbExplicit.add(p);
            }

            if (inferredProto != null && inferredProto.getNumParams() > dbExplicit.size()) {
                for (int i = 0; i < inferredProto.getNumParams(); i++) {
                    HighSymbol sym = inferredProto.getParam(i);
                    if (sym != null && "__return_storage_ptr__".equals(sym.getName())) {
                        continue;
                    }
                    String pname = (sym != null && sym.getName() != null && !sym.getName().isBlank()) ? sym.getName() : ("param_" + (params.size() + 1));
                    DataType pdt = (sym != null && sym.getDataType() != null) ? sym.getDataType() : Undefined8DataType.dataType;
                    params.add(new ParameterDefinitionImpl(pname, pdt, null));
                }
            } else {
                for (Parameter p : dbExplicit) {
                    String pname = (p.getName() != null && !p.getName().isBlank()) ? p.getName() : ("param_" + (params.size() + 1));
                    DataType pdt = p.getDataType() != null ? p.getDataType() : Undefined8DataType.dataType;
                    params.add(new ParameterDefinitionImpl(pname, pdt, null));
                }
            }

            if (queryOverride.has("param_overrides") && queryOverride.get("param_overrides").isJsonArray()) {
                for (JsonElement elem : queryOverride.getAsJsonArray("param_overrides")) {
                    JsonObject ov = elem.getAsJsonObject();
                    int idx = ov.get("index").getAsInt();
                    while (params.size() < idx) {
                        int n = params.size() + 1;
                        params.add(new ParameterDefinitionImpl("param_" + n, Undefined8DataType.dataType, null));
                    }
                    ParameterDefinition existing = params.get(idx - 1);
                    String newName = ov.has("name") && !ov.get("name").isJsonNull() ? ov.get("name").getAsString() : existing.getName();
                    DataType newType = resolveWireType(ov.getAsJsonObject("type"), dtm);
                    params.set(idx - 1, new ParameterDefinitionImpl(newName, newType, null));
                }
            }
        }

        FunctionDefinitionDataType fdef = new FunctionDefinitionDataType(HARMONY_CATEGORY, targetName, dtm);
        applyCallingConvention(fdef, fn);
        fdef.setReturnType(retType);
        fdef.setArguments(params.toArray(new ParameterDefinition[0]));
        fdef.setVarArgs(fn.hasVarArgs());
        ApplyFunctionSignatureCmd cmd = new ApplyFunctionSignatureCmd(fn.getEntryPoint(), fdef, SourceType.USER_DEFINED, true, renameOpt);
        if (!cmd.applyTo(currentProgram, monitor)) {
            throw new IllegalStateException("ApplyFunctionSignatureCmd failed: " + cmd.getStatusMsg());
        }
    }

    private static void applyCallingConvention(FunctionDefinitionDataType fdef, Function fn) {
        String cc = fn.getCallingConventionName();
        // Explicit C x64 prototypes list `this` as parameter 1 (`rcx`), so
        // normalize both `unknown` and `__thiscall` to `__fastcall`.
        String chosen = (cc != null && !cc.isBlank() && !"unknown".equals(cc) && !"__thiscall".equals(cc)) ? cc : "__fastcall";
        try {
            fdef.setCallingConvention(chosen);
        } catch (Exception ignored) {
        }
    }

    private JsonObject runDecompileAndFormat(
            Function fn,
            Address imageBase,
            Address requestedAddr,
            long rva,
            int timeoutSeconds,
            List<String> warnings) {
        JsonObject out = new JsonObject();
        out.addProperty("requested_rva", rva);
        DecompileResults res = decompiler.decompileFunction(fn, timeoutSeconds, new TaskMonitorAdapter());
        if (res.isTimedOut()) {
            return failResult(rva, "decompilation timed out after " + timeoutSeconds + "s", warnings, false);
        }
        if (res.isCancelled()) {
            return failResult(rva, "decompilation was cancelled", warnings, false);
        }
        if (!res.decompileCompleted()) {
            return failResult(rva, "decompilation failed: " + res.getErrorMessage(), warnings, false);
        }

        long entryRva = fn.getEntryPoint().subtract(imageBase);
        long offset = requestedAddr.subtract(fn.getEntryPoint());
        ClangTokenGroup markup = res.getCCodeMarkup();
        String sig;
        if (markup != null) {
            PrettyPrinter printer = new PrettyPrinter(fn, markup, new IllegalCharCppTransformer());
            DecompiledFunction df = printer.print();
            if (df == null || df.getC() == null) {
                return failResult(rva, "decompiler returned no C output", warnings, false);
            }
            sig = df.getSignature();
            addMappedLines(out, printer.getLines(), df.getC(), imageBase, requestedAddr, offset);
        } else {
            DecompiledFunction df = res.getDecompiledFunction();
            if (df == null || df.getC() == null) {
                return failResult(rva, "decompiler returned no C output", warnings, false);
            }
            sig = df.getSignature();
            out.addProperty("c_code", df.getC());
        }
        if (sig == null || sig.isBlank()) {
            sig = fn.getPrototypeString(false, true);
        }
        out.addProperty("ok", true);
        out.addProperty("entry_rva", entryRva);
        out.addProperty("offset_in_function", offset);
        out.addProperty("ghidra_name", fn.getName());
        out.addProperty("signature", sig);
        out.add("warnings", toJsonArray(warnings));
        return out;
    }

    private void addMappedLines(
            JsonObject out,
            List<ClangLine> clangLines,
            String printedC,
            Address imageBase,
            Address requestedAddr,
            long offset) {
        Address targetAddr = requestedAddr;
        if (offset != 0) {
            Instruction ins = getInstructionContaining(requestedAddr);
            if (ins != null) {
                targetAddr = ins.getAddress();
            }
        }
        long targetRva = targetAddr.subtract(imageBase);
        String[] printedLines = printedC.split("\\r?\\n", -1);

        JsonArray linesArr = new JsonArray();
        boolean anyHit = false;
        Integer bestPrecedingLine = null;
        Long bestPrecedingRva = null;
        Integer bestFollowingLine = null;
        Long bestFollowingRva = null;

        for (int i = 0; i < clangLines.size(); i++) {
            ClangLine line = clangLines.get(i);
            int lineNo = i + 1;
            String text = i < printedLines.length ? printedLines[i] : PrettyPrinter.getText(line);

            Long lineMinRva = null;
            Long lineBestPreceding = null;
            Long lineBestFollowing = null;
            boolean hit = false;

            for (ClangToken tok : line.getAllTokens()) {
                // On `goto LAB_...;` lines, ClangLabelToken's min/max address is
                // the jump destination rather than the branch instruction itself.
                boolean isGotoLabelRef = (tok instanceof ClangLabelToken) && DecompilerUtils.isGoToStatement(tok);
                Address tokMin = isGotoLabelRef ? null : tok.getMinAddress();
                Address tokMax = isGotoLabelRef ? null : tok.getMaxAddress();
                PcodeOp op = tok.getPcodeOp();
                if (op == null) {
                    op = enclosingStatementOp(tok);
                }
                Address opAddr = (op != null && op.getSeqnum() != null) ? op.getSeqnum().getTarget() : null;

                for (Address a : new Address[] { tokMin, tokMax, opAddr }) {
                    if (a != null && a.getAddressSpace().equals(imageBase.getAddressSpace()) && a.compareTo(imageBase) >= 0) {
                        long aRva = a.subtract(imageBase);
                        if (lineMinRva == null || aRva < lineMinRva) {
                            lineMinRva = aRva;
                        }
                        if (offset != 0) {
                            if (aRva <= targetRva) {
                                if (lineBestPreceding == null || aRva > lineBestPreceding) {
                                    lineBestPreceding = aRva;
                                }
                            } else if (lineBestFollowing == null || aRva < lineBestFollowing) {
                                lineBestFollowing = aRva;
                            }
                        }
                    }
                }
                if (offset != 0) {
                    if (tokMin != null && tokMax != null
                            && tokMin.getAddressSpace().equals(targetAddr.getAddressSpace())
                            && targetAddr.compareTo(tokMin) >= 0
                            && targetAddr.compareTo(tokMax) <= 0) {
                        hit = true;
                    } else if (opAddr != null && opAddr.equals(targetAddr)) {
                        hit = true;
                    }
                }
            }
            if (hit) {
                anyHit = true;
            }
            if (offset != 0) {
                if (lineBestPreceding != null && (bestPrecedingRva == null || lineBestPreceding > bestPrecedingRva)) {
                    bestPrecedingRva = lineBestPreceding;
                    bestPrecedingLine = lineNo;
                }
                if (lineBestFollowing != null && (bestFollowingRva == null || lineBestFollowing < bestFollowingRva)) {
                    bestFollowingRva = lineBestFollowing;
                    bestFollowingLine = lineNo;
                }
            }
            JsonObject lineObj = new JsonObject();
            lineObj.addProperty("text", text);
            if (lineMinRva != null) {
                lineObj.addProperty("min_rva", lineMinRva);
            }
            if (hit) {
                lineObj.addProperty("hit", true);
            }
            linesArr.add(lineObj);
        }

        out.add("lines", linesArr);
        if (offset != 0 && !anyHit) {
            if (bestPrecedingLine != null) {
                out.addProperty("nearest_line", bestPrecedingLine);
                out.addProperty("nearest_kind", "preceding");
            } else if (bestFollowingLine != null) {
                out.addProperty("nearest_line", bestFollowingLine);
                out.addProperty("nearest_kind", "following");
            }
        }
    }

    private static PcodeOp enclosingStatementOp(ClangToken tok) {
        ClangNode parent = tok.Parent();
        while (parent != null) {
            if (parent instanceof ClangStatement stmt) {
                return stmt.getPcodeOp();
            }
            parent = parent.Parent();
        }
        return null;
    }

    private Function lookupExistingFunction(Address imageBase, Address requestedAddr, Long pdataStart) {
        Function fn = getFunctionAt(requestedAddr);
        if (fn == null) {
            fn = getFunctionContaining(requestedAddr);
        }
        if (fn == null && pdataStart != null) {
            Address pdataAddr = imageBase.add(pdataStart.longValue());
            fn = getFunctionAt(pdataAddr);
            if (fn == null) {
                fn = getFunctionContaining(pdataAddr);
            }
        }
        return fn;
    }

    private JsonObject failResult(long rva, String error, List<String> warnings, boolean needsPdata) {
        JsonObject out = new JsonObject();
        out.addProperty("ok", false);
        out.addProperty("requested_rva", rva);
        out.addProperty("error", error);
        if (needsPdata) {
            out.addProperty("needs_pdata", true);
        }
        out.add("warnings", toJsonArray(warnings));
        return out;
    }

    private JsonArray toJsonArray(List<String> items) {
        JsonArray arr = new JsonArray();
        for (String s : items) {
            arr.add(s);
        }
        return arr;
    }

    private String imageBaseHex() {
        return Long.toUnsignedString(currentProgram.getImageBase().getOffset(), 16);
    }

    private static String requireString(JsonObject obj, String key) {
        if (!obj.has(key) || obj.get(key).isJsonNull()) {
            throw new IllegalArgumentException("Missing required key: " + key);
        }
        return obj.get(key).getAsString();
    }

    private static void atomicWrite(Path path, String content) throws Exception {
        Files.createDirectories(path.getParent());
        String unique = ProcessHandle.current().pid() + "-" + System.nanoTime();
        Path tmp = path.resolveSibling(path.getFileName() + "." + unique + ".tmp");
        try {
            Files.writeString(tmp, content, StandardCharsets.UTF_8);
            try {
                Files.move(tmp, path, StandardCopyOption.REPLACE_EXISTING, StandardCopyOption.ATOMIC_MOVE);
            } catch (AtomicMoveNotSupportedException ignored) {
                Files.move(tmp, path, StandardCopyOption.REPLACE_EXISTING);
            }
        } catch (Exception e) {
            try {
                Files.deleteIfExists(tmp);
            } catch (Exception ignored) {
            }
            throw e;
        }
    }

    private static void removeServerFileIfOwned(Path serverFile, long myPid) {
        try {
            if (!Files.isRegularFile(serverFile)) {
                return;
            }
            JsonObject current = JsonParser.parseString(Files.readString(serverFile, StandardCharsets.UTF_8)).getAsJsonObject();
            if (current.has("pid") && current.get("pid").getAsLong() == myPid) {
                Files.deleteIfExists(serverFile);
            }
        } catch (Exception ignored) {
        }
    }
}
