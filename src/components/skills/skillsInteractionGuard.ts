export type SkillsInteractionOwner = "legacy" | "platform";

export interface SkillsInteractionLease {
  readonly owner: SkillsInteractionOwner;
  readonly version: number;
}

export interface SkillsInteractionGuard {
  acquire: (owner: SkillsInteractionOwner) => SkillsInteractionLease | null;
  release: (lease: SkillsInteractionLease) => void;
}

export function createSkillsInteractionGuard(
  onOwnerChange: (owner: SkillsInteractionOwner | null) => void,
): SkillsInteractionGuard {
  let current: SkillsInteractionLease | null = null;
  let version = 0;

  return {
    acquire(owner) {
      if (current) return null;
      current = { owner, version: ++version };
      onOwnerChange(owner);
      return current;
    },
    release(lease) {
      if (current?.owner !== lease.owner || current.version !== lease.version) {
        return;
      }
      current = null;
      onOwnerChange(null);
    },
  };
}
