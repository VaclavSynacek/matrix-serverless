terraform {
  required_version = "= 1.12.1"
  required_providers {
    awscc = {
      source  = "hashicorp/awscc"
      version = "1.111.0"
    }
    aws = {
      source  = "hashicorp/aws"
      version = "6.74.0"
    }
  }
}
provider "aws" {
  region = "eu-central-1"
}
