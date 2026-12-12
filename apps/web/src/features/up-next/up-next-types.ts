export interface UpNextItem {
  bot_id: string;
  bot_name: string;
  automation_id: string;
  title: string;
  kind: "routine" | "look_around" | "memory_upkeep";
  next_fire_at: string;
  catch_up_due: boolean;
}
