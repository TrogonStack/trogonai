import { z } from "zod";

// Launch stages from straw-hat-team ADR 1121224116, then the two roadmap labels.
// The order is the display rank: the most dependable stage sorts first.
export const ProductStatusSchema = z.enum([
  "general_availability",
  "public_preview",
  "private_preview",
  "deprecated",
  "in_progress",
  "planned",
]);

export type ProductStatus = z.infer<typeof ProductStatusSchema>;

export const PRODUCT_STATUS_LABELS: Record<ProductStatus, string> = {
  general_availability: "GA",
  public_preview: "Public Preview",
  private_preview: "Private Preview",
  deprecated: "Deprecated",
  in_progress: "In progress",
  planned: "Planned",
};

export function compareProductStatus(left: ProductStatus, right: ProductStatus): number {
  return ProductStatusSchema.options.indexOf(left) - ProductStatusSchema.options.indexOf(right);
}

export function isLaunched(status: ProductStatus): boolean {
  return status !== "in_progress" && status !== "planned";
}
