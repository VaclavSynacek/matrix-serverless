terraform {
  required_providers {
    aws = { source = "hashicorp/aws", version = "6.74.0" }
  }
}

provider "aws" { region = "eu-central-1" }

variable "name" { type = string }
variable "hostname" { type = string }
variable "certificate_arn" { type = string }
variable "archive" {
  description = "Absolute path to a current ARM64 runtime archive, built after enabling the no-fixture option."
  type        = string
}
variable "route53_zone_id" {
  type    = string
  default = null
}
variable "users" { type = map(object({ display_name = string })) }
variable "advertise_simplified_sliding_sync" {
  description = "Opt in to the unstable native Sliding Sync profile for Element X."
  type        = bool
  default     = false
}
variable "push_archive" {
  description = "Optional absolute path to the push worker ZIP. Omit until ready to rehearse live delivery."
  type        = string
  default     = null
}

variable "enable_push_alarms" {
  description = "Opt in to recurring CloudWatch monitoring charges for push."
  type        = bool
  default     = false
}
variable "push_alarm_topic_arn" {
  description = "Optional existing SNS topic for push dead-letter alarms."
  type        = string
  default     = null
}

variable "rollback_archive" {
  type    = string
  default = null
}
variable "use_rollback" {
  type    = bool
  default = false
}

module "family" {
  source                            = "../../modules/family"
  name                              = var.name
  hostname                          = var.hostname
  certificate_arn                   = var.certificate_arn
  archive                           = var.archive
  rollback_archive                  = var.rollback_archive
  use_rollback                      = var.use_rollback
  route53_zone_id                   = var.route53_zone_id
  users                             = var.users
  push_archive                      = var.push_archive
  enable_push_alarms                = var.enable_push_alarms
  push_alarm_topic_arn              = var.push_alarm_topic_arn
  advertise_simplified_sliding_sync = var.advertise_simplified_sliding_sync
}

output "push_failure_monitor" { value = module.family.push_failure_monitor }
output "public_url" { value = module.family.public_url }
output "dns_target" { value = module.family.dns_target }
output "table_name" { value = module.family.table_name }
output "media_bucket" { value = module.family.media_bucket }
