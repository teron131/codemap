/** Working-tree graph assembly and graph facts shared by search and inspection; no analysis persists across commands. */
export {
  buildWorkingTreeGraph,
  workingTreeGraph,
  edgeRelationshipLabel,
  inventoryFileNodes,
  relatedEdges,
} from "./working-tree.js";
export type { GraphEdge, GraphNode, GraphPayload } from "./schema.js";
export { structureForFile } from "./structure.js";
