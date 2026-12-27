import { ChevronRight, type LucideIcon } from "lucide-react"

export default function LibraryRow({ icon: Icon, title, description, status, tone, open }: {
  icon?: LucideIcon; title: string; description?: string; status: string; tone?: "ok" | "error"; open: () => void
}) {
  return <button className="library-row library-item" onClick={open}>
    {Icon && <Icon size={18}/>}
    <span className="library-copy">
      <strong>{title}</strong>
      {description && <small title={description}>{description}</small>}
    </span>
    <span className="library-status" data-tone={tone}>{status}</span>
    <ChevronRight size={15}/>
  </button>
}
