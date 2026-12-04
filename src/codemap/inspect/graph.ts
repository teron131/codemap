/** Acquires the working-tree evidence for inspection, using an imports-only pass outside a small path target's neighborhood. */
import path from "node:path";

import { type InventoryEntry, runImportMap } from "../source/extraction/index.js";
import { buildWorkingTreeGraph, type GraphPayload } from "../source/graph/index.js";
import { type FileMetrics, scanFiles } from "../source/scanner/index.js";
import { inspectEmitPaths, pathTargetFiles, symbolFilePaths } from "./targets.js";

// A larger target usually reaches most of the tree in one import hop, so the separate imports-only pass stops paying: raising this slows inspecting a top-level package by up to a fifth, and lowering it gives up a two- to fourfold gain on feature directories.
const NEIGHBORHOOD_SCAN_MAX_SHARE = 0.25;

export type InspectedFile = {
  metrics: FileMetrics;
  inventoryLines: number;
};

type InspectionEvidence = {
  graph: GraphPayload;
  files: InspectedFile[];
  metricsByPath: Record<string, FileMetrics | undefined>;
};

/** Takes a normalized target; backend definitions stand in only for files the working-tree scanner cannot parse. */
export function workingTreeInspectGraph(
  root: string,
  target: string,
  inventory: InventoryEntry[],
  backendFiles: FileMetrics[],
): InspectionEvidence {
  const pathFiles = pathTargetFiles(root, target, inventory);
  // Only a path target that names files bounds what gets emitted before anything is scanned: a symbol may be defined in any file, and a target without files emits them all.
  const neighborhoodOnly =
    pathFiles !== null &&
    pathFiles.size > 0 &&
    pathFiles.size <= inventory.length * NEIGHBORHOOD_SCAN_MAX_SHARE;
  const importResult = runImportMap(root, inventory, {
    metricsFor: neighborhoodOnly ? pathFiles : null,
  });
  const metricsByPath: Record<string, FileMetrics | undefined> = importResult.fileMetrics;
  for (const metrics of backendFiles) {
    metricsByPath[metrics.relPath] = metrics;
  }
  const emitPaths = inspectEmitPaths(
    pathFiles ?? symbolFilePaths(root, target, inventory, metricsByPath),
    importResult.importMap,
  );
  if (emitPaths !== null) {
    const unscanned = [...emitPaths].filter((relPath) => metricsByPath[relPath] === undefined);
    scanFiles(
      unscanned.map((relPath) => path.join(root, relPath)),
      { displayRoot: root },
    ).forEach((metrics, index) => {
      metricsByPath[unscanned[index]!] = metrics;
    });
  }
  const structureFiles =
    emitPaths === null ? inventory : inventory.filter((item) => emitPaths.has(item.path));
  const graph = buildWorkingTreeGraph(root, inventory, importResult, { emitPaths });
  return {
    graph,
    files: inspectionFiles(root, structureFiles, metricsByPath),
    metricsByPath,
  };
}

function inspectionFiles(
  root: string,
  files: InventoryEntry[],
  metricsByPath: Record<string, FileMetrics | undefined>,
): InspectedFile[] {
  const unscanned = files.filter((item) => metricsByPath[item.path] === undefined);
  const scannedNow = new Map(
    scanFiles(
      unscanned.map((item) => path.join(root, item.path)),
      { displayRoot: root },
    ).map((metrics, index) => [unscanned[index]!.path, metrics]),
  );
  return files.map(({ path: file, sizeLines }) => ({
    metrics: metricsByPath[file] ?? scannedNow.get(file)!,
    inventoryLines: sizeLines,
  }));
}
