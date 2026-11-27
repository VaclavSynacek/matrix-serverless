terraform {
  required_providers {
    aws = { source = "hashicorp/aws", version = "6.74.0" }
  }
}

provider "aws" { region = "eu-central-1" }

variable "source_table" {
  description = "Existing table with point-in-time recovery enabled."
  type        = string
}
variable "restored_table" {
  description = "New disposable table name. Use independent state for this restore rehearsal."
  type        = string
}
variable "restore_at" {
  description = "RFC 3339 timestamp in the source table's available recovery window."
  type        = string
}

# Deliberately do not start the application or write a roster to this copy.
# Existing account activation generations, devices and sessions are preserved.
module "restore" {
  source  = "../../modules/storage"
  name    = var.restored_table
  restore = { source_name = var.source_table, at = var.restore_at }
}

output "restored_table" { value = module.restore.table.name }
