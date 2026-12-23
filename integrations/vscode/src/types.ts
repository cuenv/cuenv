/**
 * One entry of `cuenv task --output json`.
 *
 * `node` is the task itself (an object with `command` or `script`), a group (an
 * object with `"type": "group"` whose other keys are its children), or a
 * sequence (an array of steps).
 */
export interface CuenvTask {
    name: string;
    original_name?: string;
    node: TaskNodeJson;
    is_group: boolean;
    source_file?: string | null;
    /** True when the task cannot run without arguments. Reported by cuenv releases after 0.94.0. */
    needs_arguments?: boolean;
}

export type TaskNodeJson = TaskDefinition | GroupDefinition | TaskNodeJson[];

export interface GroupDefinition {
    type: 'group';
    description?: string | null;
    dependsOn?: TaskDependency[];
    [child: string]: unknown;
}

/** A dependency as `cuenv task --output json` prints it: the target's name. */
export interface TaskReference {
    _name?: string;
    [key: string]: unknown;
}

export type TaskDependency = string | TaskReference;

/**
 * Task reference for workspace-wide task listing (used by IDE completions).
 * Returned by `cuenv task --all --output json`.
 */
export interface WorkspaceTask {
    /** Project name from env.cue `name` field */
    project: string;
    /** Task name within the project (canonical dotted path) */
    task: string;
    /** Full task reference string in format "#project:task" */
    task_ref: string;
    /** Task description if available */
    description: string | null;
    /** Whether this is a task group */
    is_group: boolean;
}

export interface TaskDefinition {
    shell?: {
        command?: string;
        flag?: string;
    };
    command?: string;
    args?: string[];
    env?: Record<string, any>;
    hermetic?: boolean;
    dependsOn?: TaskDependency[];
    inputs?: string[];
    outputs?: string[];
    description?: string | null;
    // Group definitions can have nested tasks, but the CLI output currently flattens groups
    // or returns the raw structure for 'definition'.
    // If is_group is true, definition might be an object of TaskDefinitions or array.
    // However, cuenv task --output json returns a flat list of all addressable tasks.
    // We primarily care about single tasks for graph visualization.
}
